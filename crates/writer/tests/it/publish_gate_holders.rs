//! The holders a gate confirmed are named in the manifest it swaps
//! (ADR 0907, docs/specs/ebs-accept EA-iv): on a publish and on a staged
//! commit's flush; a short commit keeps its plain manifest, and a gate
//! naming none leaves the manifest as it was.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_store::ByteBuffersDirectory;
use oss_blob::{BlobStore, Emulator};
use oss_format::{CommitManifest, ShardRef};
use oss_writer::index::{Expect, Shard};
use oss_writer::mapping::Mapping;
use oss_writer::publish::{CopyGate, GateCommit, GateVerdict, PublishError, ShardPublisher};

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

/// A gate answering from a script, `Enough` once it runs out, naming
/// `names` as the holders of each commit it was asked for.
struct Naming {
    answers: Mutex<Vec<GateVerdict>>,
    names: Vec<String>,
    named: Mutex<Vec<(u64, u64)>>,
}

impl Naming {
    fn new(answers: &[GateVerdict], names: &[&str]) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.iter().rev().copied().collect()),
            names: names.iter().map(|n| (*n).to_owned()).collect(),
            named: Mutex::default(),
        })
    }
}

impl CopyGate for Naming {
    fn ready(&self) -> bool {
        true
    }

    fn confirm(&self, _commit: &GateCommit<'_>, _budget: Duration) -> GateVerdict {
        self.answers
            .lock()
            .expect("answers")
            .pop()
            .unwrap_or(GateVerdict::Enough)
    }

    fn holders(&self, commit: &GateCommit<'_>) -> Vec<String> {
        self.named
            .lock()
            .expect("named")
            .push((commit.term, commit.generation));
        self.names.clone()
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

fn publisher(store: &Arc<Emulator>, gate: &Arc<Naming>) -> ShardPublisher {
    let mut p = ShardPublisher::new(Arc::clone(store) as Arc<dyn BlobStore>, "", &SHARD)
        .expect("publisher");
    p.copy_gate(Some(Arc::clone(gate) as Arc<dyn CopyGate>));
    p
}

fn holders(store: &Emulator) -> Vec<String> {
    let key = SHARD.manifest_key("").expect("key");
    let mut buf = vec![0u8; 1 << 20];
    let read = store
        .read_register(&key, &mut buf)
        .expect("read")
        .expect("some");
    buf.truncate(read.len);
    named(&buf)
}

fn named(manifest: &[u8]) -> Vec<String> {
    let parsed = CommitManifest::parse(manifest).expect("parses");
    parsed.holders.iter().map(|h| h.to_string()).collect()
}

// docs/specs/ebs-accept AC-7
#[test]
fn a_gated_publish_names_its_confirmed_holders_in_the_register_and_the_published_manifest() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let gate = Naming::new(&[], &["h1", "h2"]);
    let mut p = publisher(&store, &gate);
    let a = commit(&mut s, "a");
    let published = p.publish(&dir, &a, 3, "node-1", 1, 1).expect("published");
    assert_eq!(holders(&store), ["h1", "h2"]);
    assert_eq!(
        named(&published.manifest),
        ["h1", "h2"],
        "what readers are pushed"
    );
    assert_eq!(gate.named.lock().expect("named").len(), 1);

    let none = Naming::new(&[], &[]);
    let mut p = publisher(&store, &none);
    let b = commit(&mut s, "b");
    let published = p.publish(&dir, &b, 3, "node-1", 2, 2).expect("published");
    assert!(holders(&store).is_empty(), "none named, none written");
    assert!(named(&published.manifest).is_empty());
}

// docs/specs/ebs-accept AC-7
#[test]
fn a_short_commit_keeps_its_plain_manifest_and_its_flush_names_that_rounds_holders() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let gate = Naming::new(&[GateVerdict::Enough, GateVerdict::Short], &["h3"]);
    let mut p = publisher(&store, &gate);
    let a = commit(&mut s, "a");
    p.publish(&dir, &a, 3, "node-1", 1, 1).expect("first");
    let b = commit(&mut s, "b");
    let short = p.publish(&dir, &b, 3, "node-1", 2, 2);
    assert!(matches!(short, Err(PublishError::CopiesShort)), "{short:?}");
    assert_eq!(
        gate.named.lock().expect("named").len(),
        1,
        "a short round names none"
    );
    let flushed = p.flush_staged().expect("flushed").expect("some");
    assert_eq!(named(&flushed.manifest), ["h3"]);
    assert_eq!(holders(&store), ["h3"]);
    assert_eq!(gate.named.lock().expect("named").len(), 2);
}
