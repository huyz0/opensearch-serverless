//! docs/specs/ebs-accept AC-5: a shard whose gate keeps the node's own copy
//! (an `ebs` index) makes no object-store PUT or GET for segment bytes, and
//! its manifest names every file in the on-disks location form.

// ARITH: test sizes and request counts are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;
use std::time::Duration;

use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_store::ByteBuffersDirectory;
use oss_blob::{BlobStore, Emulator, S3Op};
use oss_format::{CommitManifest, FileLocation, ShardRef};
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

/// A gate that keeps the node's own copy and confirms every commit.
struct Keeping;

impl CopyGate for Keeping {
    fn ready(&self) -> bool {
        true
    }

    fn keeps_own(&self) -> bool {
        true
    }

    fn confirm(&self, _commit: &GateCommit<'_>, _budget: Duration) -> GateVerdict {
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

/// Every object key in the store.
fn keys(store: &Emulator) -> Vec<String> {
    let mut out = Vec::new();
    // LIST: a test reads the whole emulator, one page.
    store
        .list_prefix("", None, 1000, &mut |key, _| out.push(key.to_owned()))
        .expect("list");
    out
}

#[test]
fn an_on_disks_publish_makes_no_request_for_segment_bytes() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let mut p = ShardPublisher::new(Arc::clone(&store) as Arc<dyn BlobStore>, "", &SHARD)
        .expect("publisher");
    p.copy_gate(Some(Arc::new(Keeping) as Arc<dyn CopyGate>));
    let mut manifests = Vec::new();
    for (n, id) in ["a", "b", "c"].into_iter().enumerate() {
        let files = commit(&mut s, id);
        let before = store.meter().count(S3Op::Put);
        let got = store.meter().count(S3Op::GetRange) + store.meter().count(S3Op::Get);
        let published = p
            .publish(&dir, &files, 3, "node-1", n as i64 + 1, n as u64 + 1)
            .expect("published");
        assert_eq!(
            store.meter().count(S3Op::Put) - before,
            1,
            "one PUT a publish: the register's swap"
        );
        assert!(
            store.meter().count(S3Op::GetRange) + store.meter().count(S3Op::Get) - got <= 1,
            "at most the register is read"
        );
        manifests.push(published.manifest);
    }
    assert!(
        keys(&store).iter().all(|k| !k.contains("t=")),
        "no segment object in the bucket: {:?}",
        keys(&store)
    );
    let last = CommitManifest::parse(manifests.last().expect("manifest")).expect("parsed");
    assert!(!last.files().is_empty());
    for file in last.files() {
        let text = file.location;
        assert!(
            matches!(text, FileLocation::OnDisks { .. }),
            "{}: {text:?}",
            file.name
        );
    }
}

#[test]
fn a_publish_with_no_gate_still_uploads() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let mut p = ShardPublisher::new(Arc::clone(&store) as Arc<dyn BlobStore>, "", &SHARD)
        .expect("publisher");
    let files = commit(&mut s, "a");
    p.publish(&dir, &files, 3, "node-1", 1, 1).expect("one");
    assert!(keys(&store).iter().any(|k| k.contains("t=3/")));
}
