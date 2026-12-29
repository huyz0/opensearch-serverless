//! A take's claim of a gated shard's register (docs/specs/metadata-on-state
//! AC-51): the commit the register holds swapped back in under the taker's
//! term, after the gate kept it as a claim, so a deposed writer's swap over
//! the same generation loses.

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

/// What the gate was asked: term, generation, file count, claim.
type Asked = (u64, u64, usize, bool);

/// Runs once, during the gate's first answer.
type Hook = Box<dyn FnOnce() + Send>;

/// A gate answering `answer`, recording each ask.
struct Recording {
    answer: GateVerdict,
    asked: Mutex<Vec<Asked>>,
    during: Mutex<Option<Hook>>,
}

impl Recording {
    fn new(answer: GateVerdict) -> Arc<Self> {
        Arc::new(Self {
            answer,
            asked: Mutex::default(),
            during: Mutex::default(),
        })
    }

    fn asked(&self) -> Vec<Asked> {
        self.asked.lock().expect("asked").clone()
    }
}

impl CopyGate for Recording {
    fn ready(&self) -> bool {
        true
    }

    fn confirm(&self, commit: &GateCommit<'_>, _: Duration) -> GateVerdict {
        self.asked.lock().expect("asked").push((
            commit.term,
            commit.generation,
            commit.entries.len(),
            commit.claim,
        ));
        if let Some(hook) = self.during.lock().expect("during").take() {
            hook();
        }
        self.answer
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

fn publisher(store: &Arc<Emulator>, gate: Option<&Arc<Recording>>) -> ShardPublisher {
    let mut p = ShardPublisher::new(Arc::clone(store) as Arc<dyn BlobStore>, "", &SHARD)
        .expect("publisher");
    p.copy_gate(gate.map(|g| Arc::clone(g) as Arc<dyn CopyGate>));
    p
}

fn register(store: &Emulator) -> (u64, Vec<u8>) {
    let key = SHARD.manifest_key("").expect("key");
    let mut buf = vec![0u8; 1 << 20];
    let read = store
        .read_register(&key, &mut buf)
        .expect("read")
        .expect("some");
    buf.truncate(read.len);
    (read.generation, buf)
}

fn names(manifest: &[u8]) -> Vec<String> {
    let parsed = CommitManifest::parse(manifest).expect("manifest");
    parsed.files().iter().map(|f| f.name.to_string()).collect()
}

// docs/specs/metadata-on-state AC-51
#[test]
fn ac51_a_claim_swaps_the_published_commit_in_under_the_takers_term_and_fences_the_old_writer() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let gate = Recording::new(GateVerdict::Enough);
    let mut old = publisher(&store, Some(&gate));
    let a = commit(&mut s, "a");
    old.publish(&dir, &a, 3, "node-1", 9, 1).expect("first");
    let (g, before) = register(&store);
    // A successor takes the shard at term 7 and claims it.
    let taker_gate = Recording::new(GateVerdict::Enough);
    let mut taker = publisher(&store, Some(&taker_gate));
    let requests = store.meter().total();
    assert_eq!(taker.claim(&dir, 7, "node-2").expect("claim"), Some(g + 1));
    assert_eq!(
        store.meter().total() - requests,
        2,
        "one register read and one swap"
    );
    let files = names(&before).len();
    assert_eq!(taker_gate.asked(), vec![(7, g, files, true)]);
    let (now, after) = register(&store);
    assert_eq!(now, g + 1);
    let parsed = CommitManifest::parse(&after).expect("manifest");
    assert_eq!(
        (parsed.term, parsed.writer.as_deref(), parsed.wal_ordinal),
        (7, Some("node-2"), -1)
    );
    assert_eq!(names(&after), names(&before));
    // The deposed writer's next swap, over the generation it remembers,
    // loses, and what it reads then is a newer term.
    let b = commit(&mut s, "b");
    let lost = old.publish(&dir, &b, 3, "node-1", 10, 2);
    assert!(
        matches!(lost, Err(PublishError::Stale { found: Some(7), .. })),
        "{lost:?}"
    );
    assert_eq!(register(&store).0, g + 1);
    // The taker publishes over its claim, asked as an ordinary commit.
    taker.publish(&dir, &b, 7, "node-2", 1, 3).expect("taker");
    assert_eq!(register(&store).0, g + 2);
    assert!(!taker_gate.asked()[1].3);
    assert_eq!(taker_gate.asked()[1].1, g + 1);
}

// docs/specs/metadata-on-state AC-51
#[test]
fn ac51_a_claim_swaps_nothing_without_a_gate_a_commit_or_a_need() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let gate = Recording::new(GateVerdict::Enough);
    // No commit published: the first publish creates the register.
    let mut taker = publisher(&store, Some(&gate));
    assert_eq!(taker.claim(&dir, 7, "node-2").expect("claim"), None);
    let a = commit(&mut s, "a");
    taker.publish(&dir, &a, 3, "node-1", 1, 1).expect("first");
    let (g, _) = register(&store);
    // No gate: no swap, and no request.
    let mut plain = publisher(&store, None);
    let requests = store.meter().total();
    assert_eq!(plain.claim(&dir, 7, "node-2").expect("claim"), None);
    assert_eq!(store.meter().total(), requests);
    // The register is this writer's in this term already (a claim whose
    // answer was lost): nothing more is swapped.
    let mut again = publisher(&store, Some(&gate));
    assert_eq!(again.claim(&dir, 3, "node-1").expect("claim"), None);
    assert_eq!(register(&store).0, g);
    // A newer term holds the register: stale.
    assert!(matches!(
        again.claim(&dir, 2, "node-3"),
        Err(PublishError::Stale { found: Some(3), .. })
    ));
}

// docs/specs/metadata-on-state AC-51
#[test]
fn ac51_a_claim_the_gate_finds_short_touches_no_register() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let mut old = publisher(&store, Some(&Recording::new(GateVerdict::Enough)));
    let a = commit(&mut s, "a");
    old.publish(&dir, &a, 3, "node-1", 1, 1).expect("first");
    let before = register(&store);
    let short = Recording::new(GateVerdict::Short);
    let mut taker = publisher(&store, Some(&short));
    assert!(matches!(
        taker.claim(&dir, 7, "node-2"),
        Err(PublishError::CopiesShort)
    ));
    assert_eq!(register(&store), before);
}

// docs/specs/metadata-on-state AC-51
#[test]
fn ac51_a_claim_lost_to_another_swap_is_asked_again_over_the_new_generation() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let mut old = publisher(&store, Some(&Recording::new(GateVerdict::Enough)));
    let a = commit(&mut s, "a");
    old.publish(&dir, &a, 3, "node-1", 1, 1).expect("first");
    let (g, bytes) = register(&store);
    // While the gate is asked, the old writer's late swap lands.
    let gate = Recording::new(GateVerdict::Enough);
    let late = Arc::clone(&store);
    *gate.during.lock().expect("during") = Some(Box::new(move || {
        let key = SHARD.manifest_key("").expect("key");
        let landed = late.swap_register(&key, g, &bytes).expect("swap");
        assert!(matches!(landed, oss_blob::SwapOutcome::Applied(_)));
    }));
    let mut taker = publisher(&store, Some(&gate));
    assert_eq!(taker.claim(&dir, 7, "node-2").expect("claim"), Some(g + 2));
    let asked: Vec<(u64, bool)> = gate.asked().iter().map(|a| (a.1, a.3)).collect();
    assert_eq!(asked, vec![(g, true), (g + 1, true)]);
    // Another writer in the same term is refused, not claimed over.
    let mut foreign = publisher(&store, Some(&gate));
    assert!(matches!(
        foreign.claim(&dir, 7, "node-3"),
        Err(PublishError::Foreign { .. })
    ));
    assert_eq!(register(&store).0, g + 2);
}

// docs/specs/metadata-on-state AC-51: the register holds a commit the take
// did not restore (a deposed writer's late swap landed after the take read
// it). Claimed, the taker's first publish would name files it never had, or
// its own same-named segment at the deposed writer's bytes; refused, the
// shard opens again from the register.
#[test]
fn ac51_a_claim_over_a_commit_the_take_did_not_restore_is_refused_touching_no_register() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let mut old = publisher(&store, Some(&Recording::new(GateVerdict::Enough)));
    let a = commit(&mut s, "a");
    old.publish(&dir, &a, 3, "node-1", 1, 1).expect("first");
    let before = register(&store);
    // The taker restored nothing of it.
    let restored = ByteBuffersDirectory::new();
    let gate = Recording::new(GateVerdict::Enough);
    let mut taker = publisher(&store, Some(&gate));
    let claimed = taker.claim(&restored, 7, "node-2");
    assert!(
        matches!(claimed, Err(PublishError::ClaimMoved)),
        "{claimed:?}"
    );
    assert!(gate.asked().is_empty(), "no holder asked");
    assert_eq!(register(&store), before);
}
