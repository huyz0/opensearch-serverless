//! The copy gate before every register swap (docs/specs/ebs-copy-confirm,
//! part 2c-i): asked over the generation the swap is over, and a refusal
//! never touches the register, never reads as a lost swap, and keeps what the
//! publisher built.

// ARITH: test sizes and request counts are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_store::ByteBuffersDirectory;
use oss_blob::{BlobStore, Emulator, S3Op};
use oss_format::ShardRef;
use oss_writer::boot_clock::BootInstant;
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

const LONG: Duration = Duration::from_secs(3_600);

/// What the gate was asked: term, generation, file count and budget.
type Asked = (u64, u64, usize, Duration);

/// A gate answering from a script, `Enough` once the script runs out.
#[derive(Default)]
struct Scripted {
    answers: Mutex<Vec<GateVerdict>>,
    ready: Mutex<bool>,
    asked: Mutex<Vec<Asked>>,
    wait: Mutex<Duration>,
    swapped: Mutex<Vec<(u64, u64)>>,
}

impl Scripted {
    fn new(answers: &[GateVerdict]) -> Arc<Self> {
        let gate = Self::default();
        *gate.ready.lock().expect("ready") = true;
        gate.answers
            .lock()
            .expect("answers")
            .extend(answers.iter().rev());
        Arc::new(gate)
    }

    fn asked(&self) -> Vec<Asked> {
        self.asked.lock().expect("asked").clone()
    }
}

impl CopyGate for Scripted {
    fn ready(&self) -> bool {
        *self.ready.lock().expect("ready")
    }

    fn confirm(&self, commit: &GateCommit<'_>, budget: Duration) -> GateVerdict {
        self.asked.lock().expect("asked").push((
            commit.term,
            commit.generation,
            commit.entries.len(),
            budget,
        ));
        std::thread::sleep(*self.wait.lock().expect("wait"));
        self.answers
            .lock()
            .expect("answers")
            .pop()
            .unwrap_or(GateVerdict::Enough)
    }

    fn swapped(&self, commit: &GateCommit<'_>) {
        self.swapped
            .lock()
            .expect("swapped")
            .push((commit.term, commit.generation));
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

fn publisher(store: &Arc<Emulator>, gate: &Arc<Scripted>) -> ShardPublisher {
    let mut p = ShardPublisher::new(Arc::clone(store) as Arc<dyn BlobStore>, "", &SHARD)
        .expect("publisher");
    p.copy_gate(Some(Arc::clone(gate) as Arc<dyn CopyGate>));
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

fn requests(store: &Emulator) -> u64 {
    store.meter().total()
}

/// A store with one commit published through `gate`, the shard and its
/// directory left to the caller.
fn first(store: &Arc<Emulator>, dir: &ByteBuffersDirectory, s: &mut Shard<'_>) -> u64 {
    let gate = Scripted::new(&[]);
    let mut p = publisher(store, &gate);
    let a = commit(s, "a");
    p.publish(dir, &a, 3, "node-1", 1, 1).expect("first");
    register(store).0
}

#[test]
fn the_gate_is_asked_over_the_generation_each_swap_is_over() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let gate = Scripted::new(&[]);
    let mut p = publisher(&store, &gate);
    let a = commit(&mut s, "a");
    let one = p.publish(&dir, &a, 3, "node-1", 1, 1).expect("one");
    let b = commit(&mut s, "b");
    let two = p.publish(&dir, &b, 3, "node-1", 2, 2).expect("two");
    let asked = gate.asked();
    assert_eq!(asked.len(), 2);
    assert_eq!(asked[0].0, 3, "the manifest's term");
    assert_eq!(
        asked[1].1, one.generation,
        "the second swap is over the first's generation"
    );
    assert_eq!(asked[1].2, b.len(), "every file of the commit");
    assert_eq!(register(&store).0, two.generation);
}

#[test]
fn a_short_commit_leaves_the_register_and_is_swapped_by_the_next_try_with_no_upload() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let generation = first(&store, &dir, &mut s);
    let gate = Scripted::new(&[GateVerdict::Enough, GateVerdict::Short]);
    let mut p = publisher(&store, &gate);
    let a = commit(&mut s, "b");
    // The publisher learns the register once.
    p.publish(&dir, &a, 3, "node-1", 2, 2).expect("learns");
    let (at, bytes) = register(&store);
    assert!(at > generation);
    let b = commit(&mut s, "c");
    let short = p.publish(&dir, &b, 3, "node-1", 3, 3);
    assert!(matches!(short, Err(PublishError::CopiesShort)), "{short:?}");
    assert_eq!(
        register(&store),
        (at, bytes),
        "a short commit is not swapped"
    );
    assert_eq!(p.last_generation(), Some(at), "the generation is kept");
    assert!(p.has_staged(), "the commit waits");
    let before = requests(&store);
    let done = p
        .publish(&dir, &b, 3, "node-1", 3, 4)
        .expect("the next try");
    assert_eq!(
        requests(&store) - before,
        1,
        "the swap alone: no upload, no register read"
    );
    assert!(done.blobs.is_empty());
    let asked = gate.asked();
    assert_eq!(asked.len(), 3);
    assert_eq!(asked[1].1, at);
    assert_eq!(asked[2].1, at, "asked again over the same generation");
    assert!(!p.has_staged());
}

#[test]
fn a_stale_answer_forgets_the_generation_and_the_next_publish_reads_the_register() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let generation = first(&store, &dir, &mut s);
    let gate = Scripted::new(&[GateVerdict::Enough, GateVerdict::Stale]);
    let mut p = publisher(&store, &gate);
    let a = commit(&mut s, "b");
    p.publish(&dir, &a, 3, "node-1", 2, 2).expect("learns");
    let (at, bytes) = register(&store);
    assert!(at > generation);
    let b = commit(&mut s, "c");
    let stale = p.publish(&dir, &b, 3, "node-1", 3, 3);
    assert!(matches!(stale, Err(PublishError::CopiesStale)), "{stale:?}");
    assert_eq!(register(&store), (at, bytes), "nothing was swapped");
    assert_eq!(p.last_generation(), None, "the register is read again");
    let gets = store.meter().count(S3Op::Get);
    p.publish(&dir, &b, 3, "node-1", 3, 4).expect("published");
    assert!(
        store.meter().count(S3Op::Get) > gets,
        "the register was read"
    );
}

#[test]
fn a_publish_that_would_swap_while_the_gate_is_not_ready_makes_no_request() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let gate = Scripted::new(&[]);
    *gate.ready.lock().expect("ready") = false;
    let mut p = publisher(&store, &gate);
    let a = commit(&mut s, "a");
    let before = requests(&store);
    let short = p.publish(&dir, &a, 3, "node-1", 1, 1);
    assert!(matches!(short, Err(PublishError::CopiesShort)), "{short:?}");
    assert_eq!(requests(&store), before, "no upload, no register read");
    assert!(gate.asked().is_empty());
}

#[test]
fn a_staging_publish_is_not_gated_and_a_short_flush_keeps_its_commit() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let gate = Scripted::new(&[GateVerdict::Enough, GateVerdict::Short]);
    let mut p = publisher(&store, &gate);
    p.use_staging(Some(LONG));
    let a = commit(&mut s, "a");
    p.publish(&dir, &a, 3, "node-1", 1, 1).expect("full");
    let (at, bytes) = register(&store);
    *gate.ready.lock().expect("ready") = false;
    let b = commit(&mut s, "b");
    let staged = p
        .publish_routine(&dir, &b, 3, "node-1", 2, 2)
        .expect("staged while not ready");
    assert!(staged.staged);
    assert_eq!(gate.asked().len(), 1, "staging asks no one");
    let not_ready = p.flush_staged();
    assert!(
        matches!(not_ready, Err(PublishError::CopiesShort)),
        "{not_ready:?}"
    );
    assert!(p.has_staged(), "kept while not ready");
    *gate.ready.lock().expect("ready") = true;
    let short = p.flush_staged();
    assert!(matches!(short, Err(PublishError::CopiesShort)), "{short:?}");
    assert!(p.has_staged(), "the staged commit is put back");
    assert_eq!(p.last_generation(), Some(at));
    assert_eq!(register(&store), (at, bytes.clone()));
    let flushed = p.flush_staged().expect("flushed").expect("some");
    assert_eq!(flushed.manifest, staged.manifest);
    let asked = gate.asked();
    assert_eq!(asked[1].1, at);
    assert_eq!(asked[2].1, at);
    assert_ne!(register(&store).1, bytes);
}

#[test]
fn a_gate_that_outlasts_the_pack_deadline_swaps_nothing() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let gate = Scripted::new(&[]);
    let mut p = publisher(&store, &gate);
    p.use_staging(Some(LONG));
    let a = commit(&mut s, "a");
    p.publish(&dir, &a, 3, "node-1", 1, 1).expect("full");
    let b = commit(&mut s, "b");
    p.publish_routine(&dir, &b, 3, "node-1", 2, 2)
        .expect("staged");
    let (at, bytes) = register(&store);
    p.set_swap_deadline(Duration::from_millis(150));
    *gate.wait.lock().expect("wait") = Duration::from_millis(250);
    let late = p.flush_staged();
    assert!(matches!(late, Err(PublishError::PackExpired)), "{late:?}");
    assert_eq!(register(&store), (at, bytes), "nothing was swapped");
    let budget = gate.asked()[1].3;
    assert!(
        budget <= Duration::from_millis(150),
        "the budget is what is left of the pack deadline: {budget:?}"
    );
}

#[test]
fn a_lost_swap_asks_again_over_the_generation_the_retry_is_over() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let gate = Scripted::new(&[]);
    let mut p = publisher(&store, &gate);
    let a = commit(&mut s, "a");
    let one = p.publish(&dir, &a, 3, "node-1", 1, 1).expect("one");
    // The same writer from a publisher made anew moves the register.
    let other = Scripted::new(&[]);
    let mut again = publisher(&store, &other);
    let b = commit(&mut s, "b");
    again.publish(&dir, &b, 3, "node-1", 2, 2).expect("moved");
    let moved = register(&store).0;
    let c = commit(&mut s, "c");
    p.publish(&dir, &c, 3, "node-1", 3, 3).expect("retried");
    let asked: Vec<u64> = gate.asked().iter().map(|a| a.1).collect();
    assert_eq!(
        asked[1..],
        [one.generation, moved],
        "the lost swap's generation, then the one read after it"
    );
}

#[test]
fn a_refusal_never_publishes_whatever_the_register_does() {
    // Every refusal against a register another publisher may have moved:
    // never `Ok`, never superseded, never a swap.
    for verdict in [GateVerdict::Short, GateVerdict::Stale] {
        for moved in [false, true] {
            let dir = ByteBuffersDirectory::new();
            let mut s = shard(&dir);
            let store = Arc::new(Emulator::new(1 << 30, 7));
            let gate = Scripted::new(&[GateVerdict::Enough, verdict, verdict]);
            let mut p = publisher(&store, &gate);
            let a = commit(&mut s, "a");
            p.publish(&dir, &a, 3, "node-1", 1, 1).expect("one");
            if moved {
                let mut again = publisher(&store, &Scripted::new(&[]));
                let b = commit(&mut s, "b");
                again.publish(&dir, &b, 3, "node-1", 2, 2).expect("moved");
            }
            let held = register(&store);
            let c = commit(&mut s, "c");
            let refused = p.publish(&dir, &c, 3, "node-1", 3, 3);
            assert!(
                matches!(
                    refused,
                    Err(PublishError::CopiesShort | PublishError::CopiesStale)
                ),
                "{verdict:?} moved {moved}: {refused:?}"
            );
            assert_eq!(register(&store), held, "{verdict:?} moved {moved}");
        }
    }
}

#[test]
fn a_short_first_publish_keeps_the_generation_it_read() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let generation = first(&store, &dir, &mut s);
    let gate = Scripted::new(&[GateVerdict::Short]);
    let mut p = publisher(&store, &gate);
    let b = commit(&mut s, "b");
    let short = p.publish(&dir, &b, 3, "node-1", 2, 2);
    assert!(matches!(short, Err(PublishError::CopiesShort)), "{short:?}");
    assert_eq!(p.last_generation(), Some(generation));
    let before = requests(&store);
    p.publish(&dir, &b, 3, "node-1", 2, 3).expect("published");
    assert_eq!(requests(&store) - before, 1, "the swap alone");
}

#[test]
fn a_due_routine_publish_waits_while_the_gate_is_not_ready() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let gate = Scripted::new(&[]);
    let mut p = publisher(&store, &gate);
    // A checkpoint age of zero: every routine publish is due to swap.
    p.use_staging(Some(Duration::ZERO));
    let a = commit(&mut s, "a");
    p.publish(&dir, &a, 3, "node-1", 1, 1).expect("full");
    let held = register(&store);
    *gate.ready.lock().expect("ready") = false;
    let b = commit(&mut s, "b");
    let before = requests(&store);
    let short = p.publish_routine(&dir, &b, 3, "node-1", 2, 2);
    assert!(matches!(short, Err(PublishError::CopiesShort)), "{short:?}");
    assert_eq!(requests(&store), before, "no upload");
    assert_eq!(register(&store), held);
}

#[test]
fn a_stale_flush_forgets_the_generation() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let gate = Scripted::new(&[GateVerdict::Enough, GateVerdict::Stale]);
    let mut p = publisher(&store, &gate);
    p.use_staging(Some(LONG));
    let a = commit(&mut s, "a");
    p.publish(&dir, &a, 3, "node-1", 1, 1).expect("full");
    let b = commit(&mut s, "b");
    p.publish_routine(&dir, &b, 3, "node-1", 2, 2)
        .expect("staged");
    let held = register(&store);
    let stale = p.flush_staged();
    assert!(matches!(stale, Err(PublishError::CopiesStale)), "{stale:?}");
    assert_eq!(p.last_generation(), None);
    assert_eq!(register(&store), held);
}

#[test]
fn a_publish_reusing_a_staged_commit_counts_its_age_against_the_pack_deadline() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let gate = Scripted::new(&[]);
    let mut p = publisher(&store, &gate);
    p.use_staging(Some(LONG));
    let a = commit(&mut s, "a");
    p.publish(&dir, &a, 3, "node-1", 1, 1).expect("full");
    let b = commit(&mut s, "b");
    p.publish_routine(&dir, &b, 3, "node-1", 2, 2)
        .expect("staged");
    let held = register(&store);
    p.set_swap_deadline(Duration::from_millis(150));
    *gate.wait.lock().expect("wait") = Duration::from_millis(250);
    // A full publish of the staged files: nothing new to upload.
    let late = p.publish(&dir, &b, 3, "node-1", 2, 3);
    assert!(matches!(late, Err(PublishError::PackExpired)), "{late:?}");
    assert_eq!(register(&store), held, "nothing was swapped");
    assert!(gate.asked()[1].3 <= Duration::from_millis(150));
}

mod adoption;

// docs/specs/ebs-disk-weights AC-9
#[test]
fn the_gate_is_told_of_each_applied_swap_and_never_of_a_lost_one() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let gate = Scripted::new(&[]);
    let mut p = publisher(&store, &gate);
    let a = commit(&mut s, "a");
    let one = p.publish(&dir, &a, 3, "node-1", 1, 1).expect("one");
    let other = Scripted::new(&[]);
    let mut again = publisher(&store, &other);
    let b = commit(&mut s, "b");
    again.publish(&dir, &b, 3, "node-1", 2, 2).expect("moved");
    let moved = register(&store).0;
    let c = commit(&mut s, "c");
    p.publish(&dir, &c, 3, "node-1", 3, 3).expect("retried");
    let asked: Vec<(u64, u64)> = gate.asked().iter().map(|a| (a.0, a.1)).collect();
    assert_eq!(asked.len(), 3, "{asked:?}");
    assert_eq!(
        *gate.swapped.lock().expect("swapped"),
        [asked[0], (asked[2].0, moved)],
        "the first swap and the retry, not the lost swap over {}",
        one.generation
    );
    // A short commit swaps nothing and tells nothing.
    let short = Scripted::new(&[GateVerdict::Short]);
    let mut q = publisher(&store, &short);
    let d = commit(&mut s, "d");
    assert!(q.publish(&dir, &d, 3, "node-1", 4, 4).is_err());
    assert!(short.swapped.lock().expect("swapped").is_empty());
}
