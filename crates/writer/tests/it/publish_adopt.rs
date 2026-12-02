//! Adopting a predecessor's staged commit into the publisher (docs/specs/
//! open-from-logged-commit): the commit rides the successor's own publish,
//! and a lost swap is never retried over a register that moved.

// ARITH: test sizes and request counts are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;
use std::time::Duration;

use oss_writer::boot_clock::BootInstant;

use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_store::ByteBuffersDirectory;
use oss_blob::{BlobStore, Emulator, S3Op};
use oss_format::{CommitManifest, ShardRef};
use oss_writer::index::{Expect, Shard};
use oss_writer::mapping::Mapping;
use oss_writer::publish::{PublishError, ShardPublisher};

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

fn publisher(store: &Arc<Emulator>, staging: bool) -> ShardPublisher {
    let mut p = ShardPublisher::new(Arc::clone(store) as Arc<dyn BlobStore>, "", &SHARD)
        .expect("publisher");
    p.use_staging(staging.then_some(LONG));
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

/// node-1 at term 3: `a` in the register, `b` staged. Returns the staged
/// manifest and the register's generation and bytes.
struct Left {
    staged: Vec<u8>,
    files: Vec<String>,
}

fn predecessor(store: &Arc<Emulator>, dir: &ByteBuffersDirectory, s: &mut Shard<'_>) -> Left {
    let mut one = publisher(store, true);
    let a = commit(s, "a");
    assert!(
        !one.publish(dir, &a, 3, "node-1", 1, 1)
            .expect("full")
            .staged
    );
    let b = commit(s, "b");
    let done = one
        .publish_routine(dir, &b, 3, "node-1", 2, 1)
        .expect("routine");
    assert!(done.staged, "b is staged");
    Left {
        staged: done.manifest,
        files: b,
    }
}

fn puts(store: &Emulator) -> u64 {
    store.meter().count(S3Op::Put)
}

#[test]
fn an_adopted_commit_is_swapped_in_by_the_successors_publish_with_no_upload() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let left = predecessor(&store, &dir, &mut s);
    let (generation, before) = register(&store);
    let mut two = publisher(&store, false);
    two.adopt_commit(&left.staged, generation, BootInstant::now())
        .expect("adopts");
    let puts_before = puts(&store);
    let done = two
        .publish(&dir, &left.files, 4, "node-2", -1, 2)
        .expect("publishes");
    assert_eq!(puts(&store) - puts_before, 1, "the swap alone");
    assert!(done.blobs.is_empty(), "nothing uploaded again");
    let (after, bytes) = register(&store);
    assert!(after > generation);
    assert_ne!(bytes, before);
    let manifest = CommitManifest::parse(&bytes).expect("parses");
    assert_eq!(manifest.term, 4, "written under the successor's term");
    assert!(manifest.file(&left.files[0]).is_some());
}

#[test]
fn a_swap_lost_after_adopting_is_not_retried_over_the_register_that_moved() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let left = predecessor(&store, &dir, &mut s);
    let (generation, _) = register(&store);
    let mut two = publisher(&store, false);
    two.adopt_commit(&left.staged, generation, BootInstant::now())
        .expect("adopts");
    // The returning predecessor writes its checkpoint first.
    let mut returned = publisher(&store, false);
    let c = commit(&mut s, "c");
    returned
        .publish(&dir, &c, 3, "node-1", 3, 3)
        .expect("a full publish");
    let (moved, theirs) = register(&store);
    assert!(moved > generation);
    let lost = two.publish(&dir, &left.files, 4, "node-2", -1, 4);
    assert!(matches!(lost, Err(PublishError::AdoptionLost)), "{lost:?}");
    assert_eq!(register(&store), (moved, theirs), "the register is theirs");
}

#[test]
fn an_adopted_commit_past_the_pack_deadline_is_not_swapped_in() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let left = predecessor(&store, &dir, &mut s);
    let (generation, bytes) = register(&store);
    let mut two = publisher(&store, false);
    two.set_swap_deadline(Duration::from_millis(50));
    let landed = BootInstant::now();
    two.adopt_commit(&left.staged, generation, landed)
        .expect("adopts");
    std::thread::sleep(Duration::from_millis(80));
    let late = two.publish(&dir, &left.files, 4, "node-2", -1, 2);
    assert!(matches!(late, Err(PublishError::PackExpired)), "{late:?}");
    assert_eq!(register(&store), (generation, bytes), "nothing was swapped");
}

#[test]
fn staged_sequences_continue_above_the_adopted_commit() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let left = predecessor(&store, &dir, &mut s);
    let staged_seq = CommitManifest::parse(&left.staged)
        .expect("parses")
        .stage_sequence;
    assert!(staged_seq >= 0);
    let (generation, _) = register(&store);
    let mut two = publisher(&store, true);
    two.adopt_commit(&left.staged, generation, BootInstant::now())
        .expect("adopts");
    two.publish(&dir, &left.files, 4, "node-2", -1, 2)
        .expect("publishes");
    let (_, bytes) = register(&store);
    let seq = CommitManifest::parse(&bytes)
        .expect("parses")
        .stage_sequence;
    assert!(seq > staged_seq, "{seq} should exceed {staged_seq}");
}

#[test]
fn a_publisher_made_again_in_the_same_term_continues_the_registers_stage_sequence() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let left = predecessor(&store, &dir, &mut s);
    let (_, bytes) = register(&store);
    let held = CommitManifest::parse(&bytes)
        .expect("parses")
        .stage_sequence;
    assert!(held >= 0);
    // The same node and term, a publisher made anew: it starts counting from
    // what the register holds, or a logged commit left behind would look newer.
    let mut again = publisher(&store, true);
    again
        .publish(&dir, &left.files, 3, "node-1", 4, 5)
        .expect("publishes");
    let (_, bytes) = register(&store);
    let now = CommitManifest::parse(&bytes)
        .expect("parses")
        .stage_sequence;
    assert!(now > held, "{now} should exceed {held}");
}

#[test]
fn a_dropped_adoption_builds_on_the_register_as_it_is() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let left = predecessor(&store, &dir, &mut s);
    let (generation, _) = register(&store);
    let mut two = publisher(&store, false);
    two.adopt_commit(&left.staged, generation, BootInstant::now())
        .expect("adopts");
    let mut returned = publisher(&store, false);
    let c = commit(&mut s, "c");
    returned
        .publish(&dir, &c, 3, "node-1", 3, 3)
        .expect("a full publish");
    two.drop_adopted();
    assert!(!two.has_adopted());
    let done = two
        .publish(&dir, &c, 4, "node-2", -1, 4)
        .expect("publishes");
    assert!(!done.superseded);
    let (_, bytes) = register(&store);
    assert_eq!(CommitManifest::parse(&bytes).expect("parses").term, 4);
}

/// node-1 at term 3 with `a` published; node-2 adopts that commit for a
/// hand-over, and node-1 then publishes `c` over it, against the move's
/// order. Returns node-2's publisher and node-1's register.
fn handed_then_moved(
    store: &Arc<Emulator>,
    dir: &ByteBuffersDirectory,
    s: &mut Shard<'_>,
) -> (ShardPublisher, (u64, Vec<u8>)) {
    let mut one = publisher(store, false);
    let a = commit(s, "a");
    one.publish(dir, &a, 3, "node-1", 1, 1).expect("a");
    let (generation, bytes) = register(store);
    let mut two = publisher(store, false);
    two.adopt_handed(&bytes, generation).expect("adopts");
    let c = commit(s, "c");
    one.publish(dir, &c, 3, "node-1", 2, 2).expect("c");
    (two, register(store))
}

#[test]
fn a_handed_over_commit_lost_once_is_lost_for_every_later_publish() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let (mut two, moved) = handed_then_moved(&store, &dir, &mut s);
    let files = commit(&mut s, "d");
    for round in 0..3 {
        let lost = two.publish(&dir, &files, 4, "node-2", -1, 3 + round);
        assert!(
            matches!(lost, Err(PublishError::AdoptionLost)),
            "{round}: {lost:?}"
        );
        assert!(two.adoption_lost());
        assert_eq!(register(&store), moved, "never overwritten");
    }
    assert!(matches!(
        two.flush_staged(),
        Err(PublishError::AdoptionLost)
    ));
}

#[test]
fn a_routine_publish_after_a_hand_over_never_stages_and_is_lost_when_the_register_moved() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let mut one = publisher(&store, false);
    let a = commit(&mut s, "a");
    one.publish(&dir, &a, 3, "node-1", 1, 1).expect("a");
    let (generation, bytes) = register(&store);
    let mut two = publisher(&store, true);
    two.adopt_handed(&bytes, generation).expect("adopts");
    // The adopted commit names the holder's term and node: nothing stages
    // over it, so the first publish is the register write that checks it.
    let c = commit(&mut s, "c");
    one.publish(&dir, &c, 3, "node-1", 2, 2).expect("c");
    let moved = register(&store);
    let files = commit(&mut s, "d");
    let lost = two.publish_routine(&dir, &files, 4, "node-2", -1, 3);
    assert!(matches!(lost, Err(PublishError::AdoptionLost)), "{lost:?}");
    assert!(matches!(
        two.flush_staged(),
        Err(PublishError::AdoptionLost)
    ));
    let again = two.publish_routine(&dir, &files, 4, "node-2", -1, 4);
    assert!(
        matches!(again, Err(PublishError::AdoptionLost)),
        "{again:?}"
    );
    assert_eq!(register(&store), moved, "never overwritten");
}

#[test]
fn a_handed_over_commit_swapped_in_once_lets_later_publishes_run_as_usual() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let mut one = publisher(&store, false);
    let a = commit(&mut s, "a");
    one.publish(&dir, &a, 3, "node-1", 1, 1).expect("a");
    let (generation, bytes) = register(&store);
    let mut two = publisher(&store, false);
    two.adopt_handed(&bytes, generation).expect("adopts");
    let b = commit(&mut s, "b");
    two.publish(&dir, &b, 4, "node-2", -1, 2)
        .expect("swaps over it");
    assert!(!two.adoption_lost());
    let c = commit(&mut s, "c");
    two.publish(&dir, &c, 4, "node-2", -1, 3).expect("as usual");
}

#[test]
fn a_handed_over_commit_survives_a_failed_upload_and_the_retry_swaps_over_it() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let mut one = publisher(&store, false);
    let a = commit(&mut s, "a");
    one.publish(&dir, &a, 3, "node-1", 1, 1).expect("a");
    let (generation, bytes) = register(&store);
    let mut two = publisher(&store, false);
    two.adopt_handed(&bytes, generation).expect("adopts");
    let b = commit(&mut s, "b");
    store.fail_next(S3Op::Put, 64);
    assert!(
        two.publish(&dir, &b, 4, "node-2", -1, 2).is_err(),
        "the upload fails"
    );
    assert!(!two.adoption_lost(), "an upload error loses nothing");
    store.fail_next(S3Op::Put, 0);
    two.publish(&dir, &b, 4, "node-2", -1, 3).expect("retried");
    let (now, _) = register(&store);
    assert_eq!(now, generation + 1, "swapped over the adopted generation");
}

#[test]
fn a_handed_over_commit_first_published_past_the_swap_deadline_still_swaps_over_it() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let mut one = publisher(&store, false);
    let a = commit(&mut s, "a");
    one.publish(&dir, &a, 3, "node-1", 1, 1).expect("a");
    let (generation, bytes) = register(&store);
    let mut two = publisher(&store, false);
    two.set_swap_deadline(Duration::from_millis(1));
    two.adopt_handed(&bytes, generation).expect("adopts");
    std::thread::sleep(Duration::from_millis(20));
    let b = commit(&mut s, "b");
    two.publish(&dir, &b, 4, "node-2", -1, 2)
        .expect("an idle shard publishes");
    assert_eq!(register(&store).0, generation + 1);
}

#[test]
fn a_takeover_with_nothing_to_replay_swaps_the_adopted_commit_in_without_a_new_commit_point() {
    use oss_writer::takeover::{Engine, ShardEngine};
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let left = predecessor(&store, &dir, &mut s);
    let (generation, _) = register(&store);
    let mut two = publisher(&store, false);
    two.adopt_commit(&left.staged, generation, BootInstant::now())
        .expect("adopts");
    let puts_before = puts(&store);
    let mut engine = ShardEngine::new(&mut s, &dir, &mut two, "node-2", 2);
    let done = engine.publish(4).expect("publishes");
    assert!(
        done.blobs.is_empty(),
        "no commit point uploaded: {:?}",
        done.blobs
    );
    assert_eq!(puts(&store) - puts_before, 1, "the swap alone");
    let (_, bytes) = register(&store);
    let manifest = CommitManifest::parse(&bytes).expect("parses");
    assert_eq!(manifest.term, 4);
    for f in &left.files {
        assert!(manifest.file(f).is_some(), "{f}");
    }
}

#[test]
fn a_record_replayed_over_an_adopted_commit_is_published_with_it() {
    use oss_format::WalRecord;
    use oss_writer::takeover::{Engine, ShardEngine};
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let left = predecessor(&store, &dir, &mut s);
    let (generation, _) = register(&store);
    let mut two = publisher(&store, false);
    two.adopt_commit(&left.staged, generation, BootInstant::now())
        .expect("adopts");
    let mut engine = ShardEngine::new(&mut s, &dir, &mut two, "node-2", 2);
    let record = WalRecord::index("c".to_owned(), r#"{"n":3}"#.to_owned(), 9, 3, 1);
    assert!(engine.replay(&record).expect("applies"));
    let done = engine.publish(4).expect("publishes");
    assert!(
        !done.blobs.is_empty(),
        "the replayed record's segment is uploaded"
    );
    let (_, bytes) = register(&store);
    let manifest = CommitManifest::parse(&bytes).expect("parses");
    assert!(
        manifest
            .files()
            .iter()
            .any(|f| !left.files.iter().any(|n| n == f.name.as_ref())),
        "the register names a file the adopted commit did not"
    );
}

#[test]
fn a_publish_with_no_adopted_commit_commits_what_the_shard_holds() {
    use oss_writer::takeover::{Engine, ShardEngine};
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let mut p = publisher(&store, false);
    s.index("a", br#"{"n":1}"#, false, &Expect::default())
        .expect("indexed");
    let mut engine = ShardEngine::new(&mut s, &dir, &mut p, "node-2", 2);
    let done = engine.publish(4).expect("publishes");
    assert!(
        !done.blobs.is_empty(),
        "the indexed document's segment is uploaded"
    );
}

#[test]
fn a_publish_whose_swap_answer_is_lost_leaves_no_generation_to_trust() {
    use oss_blob::emulator::hold::Release;
    // The PUTs a second publish makes, the register's swap last.
    let measured = {
        let dir = ByteBuffersDirectory::new();
        let mut s = shard(&dir);
        let store = Arc::new(Emulator::new(1 << 30, 7));
        let mut p = publisher(&store, false);
        let a = commit(&mut s, "a");
        p.publish(&dir, &a, 3, "node-1", 1, 1).expect("published");
        let b = commit(&mut s, "b");
        let before = puts(&store);
        p.publish(&dir, &b, 3, "node-1", 2, 1).expect("published");
        u32::try_from(puts(&store) - before).expect("few")
    };
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let mut p = publisher(&store, false);
    let a = commit(&mut s, "a");
    let done = p.publish(&dir, &a, 3, "node-1", 1, 1).expect("published");
    assert_eq!(p.last_generation(), Some(done.generation));
    let b = commit(&mut s, "b");
    let holds = store.hold_next(S3Op::Put, measured);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for (i, hold) in holds.iter().enumerate() {
                assert!(hold.wait_arrived(Duration::from_secs(10)));
                let last = i + 1 == holds.len();
                hold.release(if last {
                    Release::LandThenFail
                } else {
                    Release::Land
                });
            }
        });
        assert!(
            p.publish(&dir, &b, 3, "node-1", 2, 1).is_err(),
            "answer lost"
        );
    });
    assert_ne!(register(&store).0, done.generation, "the swap landed");
    assert_eq!(
        p.last_generation(),
        None,
        "a swap whose answer was lost leaves its generation unknown"
    );
}
