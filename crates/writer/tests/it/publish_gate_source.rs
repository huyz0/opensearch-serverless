//! docs/specs/ebs-accept AC-6: the gate is handed the commit's files the
//! register does not hold yet, readable from the publisher's directory
//! with no request, byte for byte what the upload wrote.

// ARITH: test sizes and request counts are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_store::ByteBuffersDirectory;
use oss_blob::{BlobError, BlobStore, ByteRange, Emulator};
use oss_format::{FileLocation, ShardRef};
use oss_writer::index::{Expect, Shard};
use oss_writer::mapping::Mapping;
use oss_writer::publish::{CopyGate, GateCommit, GateVerdict, ShardPublisher};

const VERSION: LuceneVersion = LuceneVersion {
    major: 10,
    minor: 4,
    bugfix: 0,
};

const SHARD: ShardRef<'static> = ShardRef {
    index: "logs",
    uuid: "u1",
    shard: 0,
};

/// One file as the gate read it: name, key, offset, and the bytes, or the
/// error the source gave.
type Read = (String, String, u64, Result<Vec<u8>, BlobError>);

/// A gate that reads every packed file of the commit through its source,
/// noting the store's request count as it does.
struct Reading {
    store: Arc<Emulator>,
    reads: Mutex<Vec<Vec<Read>>>,
    requests: Mutex<Vec<u64>>,
    /// Whether it keeps the node's own copy.
    own: bool,
}

impl CopyGate for Reading {
    fn ready(&self) -> bool {
        true
    }

    fn keeps_own(&self) -> bool {
        self.own
    }

    fn confirm(&self, commit: &GateCommit<'_>, _budget: Duration) -> GateVerdict {
        let before = self.store.meter().total();
        let source = commit.source.expect("a source");
        let mut reads = Vec::new();
        for entry in commit.entries {
            let Ok(FileLocation::Packed {
                term_dir,
                blob,
                offset,
                length,
            }) = FileLocation::parse(&entry.location)
            else {
                continue;
            };
            let key = format!("{}{term_dir}/{blob}", SHARD.base_path("").expect("base"));
            let mut bytes = Vec::new();
            let got = source
                .get_range(
                    &key,
                    ByteRange::From {
                        start: offset,
                        len: length,
                    },
                    &mut [0u8; 7],
                    &mut |chunk: &[u8]| {
                        bytes.extend_from_slice(chunk);
                        Ok(())
                    },
                )
                .map(|_| bytes);
            reads.push((entry.name.to_owned(), key, offset, got));
        }
        self.requests
            .lock()
            .expect("requests")
            .push(self.store.meter().total() - before);
        self.reads.lock().expect("reads").push(reads);
        GateVerdict::Enough
    }
}

fn shard(dir: &ByteBuffersDirectory) -> Shard<'_> {
    let mut w = IndexWriter::open(dir, Vec::new(), "Lucene104", VERSION).expect("writer");
    w.enable_explicit_documents().expect("explicit");
    let mapping = Mapping::parse(br#"{"properties":{"n":{"type":"integer"}}}"#).expect("mapping");
    Shard::new(dir, w, mapping, 3, Box::new(|| 0)).expect("shard")
}

fn commit(s: &mut Shard<'_>, id: &str) -> Vec<String> {
    s.index(id, br#"{"n":1}"#, false, &Expect::default())
        .expect("indexed");
    s.refresh().expect("refresh");
    s.committed_files().expect("files")
}

/// The bytes the upload wrote at `key`, from `offset`, `len` long.
fn uploaded(store: &Emulator, key: &str, offset: u64, len: usize) -> Vec<u8> {
    let mut out = Vec::new();
    store
        .get(
            key,
            ByteRange::From {
                start: offset,
                len: len as u64,
            },
            &mut [0u8; 4096],
            &mut |chunk: &[u8]| {
                out.extend_from_slice(chunk);
                Ok(())
            },
        )
        .expect("uploaded");
    out
}

#[test]
fn the_gate_reads_the_fresh_files_from_the_directory_with_no_request() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let gate = Arc::new(Reading {
        store: Arc::clone(&store),
        reads: Mutex::new(Vec::new()),
        requests: Mutex::new(Vec::new()),
        own: false,
    });
    let mut p = ShardPublisher::new(Arc::clone(&store) as Arc<dyn BlobStore>, "", &SHARD)
        .expect("publisher");
    p.copy_gate(Some(Arc::clone(&gate) as Arc<dyn CopyGate>));
    let a = commit(&mut s, "a");
    p.publish(&dir, &a, 3, "node-1", 1, 1).expect("one");
    let b = commit(&mut s, "b");
    p.publish(&dir, &b, 3, "node-1", 2, 2).expect("two");

    assert_eq!(
        *gate.requests.lock().unwrap(),
        [0, 0],
        "no request reads them"
    );
    let reads = gate.reads.lock().unwrap();
    let (first, second) = (&reads[0], &reads[1]);
    assert!(!first.is_empty(), "the first commit's files are all fresh");
    for (name, key, offset, got) in first {
        let bytes = got.as_ref().unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(
            bytes,
            &uploaded(&store, key, *offset, bytes.len()),
            "{name}"
        );
    }
    let held: Vec<&String> = first.iter().map(|r| &r.0).collect();
    let mut fresh = 0;
    for (name, key, offset, got) in second {
        if held.contains(&name) {
            assert_eq!(got, &Err(BlobError::NotFound), "{name} is in the register");
        } else {
            fresh += 1;
            let bytes = got.as_ref().unwrap_or_else(|e| panic!("{name}: {e:?}"));
            assert_eq!(
                bytes,
                &uploaded(&store, key, *offset, bytes.len()),
                "{name}"
            );
        }
    }
    assert!(fresh > 0, "the second commit has fresh files");
}

#[test]
fn a_file_an_earlier_staged_publish_uploaded_is_still_fresh() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let gate = Arc::new(Reading {
        store: Arc::clone(&store),
        reads: Mutex::new(Vec::new()),
        requests: Mutex::new(Vec::new()),
        own: false,
    });
    let mut p = ShardPublisher::new(Arc::clone(&store) as Arc<dyn BlobStore>, "", &SHARD)
        .expect("publisher");
    p.copy_gate(Some(Arc::clone(&gate) as Arc<dyn CopyGate>));
    p.use_staging(Some(Duration::from_secs(3_600)));
    let a = commit(&mut s, "a");
    p.publish(&dir, &a, 3, "node-1", 1, 1).expect("full");
    let b = commit(&mut s, "b");
    let staged = p
        .publish_routine(&dir, &b, 3, "node-1", 2, 2)
        .expect("staged");
    assert!(staged.staged);
    let c = commit(&mut s, "c");
    p.publish(&dir, &c, 3, "node-1", 3, 3).expect("swapped");

    let reads = gate.reads.lock().unwrap();
    assert_eq!(reads.len(), 2, "the staged publish asked no one");
    let in_register: Vec<&String> = reads[0].iter().map(|r| &r.0).collect();
    // The files the staged commit uploaded that the swapped commit still names.
    let only_b: Vec<_> = reads[1]
        .iter()
        .filter(|r| b.contains(&r.0) && !in_register.contains(&&r.0))
        .collect();
    assert!(
        !only_b.is_empty(),
        "the swapped commit names files the staged commit uploaded"
    );
    for (name, key, offset, got) in only_b {
        let bytes = got.as_ref().unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(
            bytes,
            &uploaded(&store, key, *offset, bytes.len()),
            "{name}"
        );
    }
}

#[test]
fn a_shard_whose_gate_keeps_its_own_copy_never_stages() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let gate = Arc::new(Reading {
        store: Arc::clone(&store),
        reads: Mutex::new(Vec::new()),
        requests: Mutex::new(Vec::new()),
        own: true,
    });
    let mut p = ShardPublisher::new(Arc::clone(&store) as Arc<dyn BlobStore>, "", &SHARD)
        .expect("publisher");
    p.copy_gate(Some(Arc::clone(&gate) as Arc<dyn CopyGate>));
    p.use_staging(Some(Duration::from_secs(3_600)));
    let a = commit(&mut s, "a");
    p.publish(&dir, &a, 3, "node-1", 1, 1).expect("full");
    let b = commit(&mut s, "b");
    let routine = p
        .publish_routine(&dir, &b, 3, "node-1", 2, 2)
        .expect("routine");
    assert!(!routine.staged, "swapped, not staged");
    assert!(!p.has_staged());
    assert_eq!(gate.reads.lock().unwrap().len(), 2, "each publish asked");
}
