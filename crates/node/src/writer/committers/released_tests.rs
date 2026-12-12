//! The released-shard list: which runs it marks published, when it looks
//! again, and what it never touches.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, Emulator};
use oss_format::{NodeLogEpoch, ShardKey, WalRecord};
use oss_writer::log::{
    CommitterConfig, EpochLease, NodeLogCommitter, NodeLogStore, Refusal, ShardAdmission,
};

use super::{
    FIRST_WAIT, Fate, MAX_LOOKS, MAX_RELEASED, MOST_WAIT, PER_PASS, Released, ReleasedStats,
};

struct Lease;
impl EpochLease for Lease {
    fn record(&self, _: &[NodeLogEpoch]) -> Result<(), Refusal> {
        Ok(())
    }
}
impl ShardAdmission for Lease {
    fn admit(&self, _: &ShardKey, _: i64, _: u64) -> Result<(), Refusal> {
        Ok(())
    }
}

fn committer() -> Arc<NodeLogCommitter> {
    let blobs = Arc::new(Emulator::new(1 << 28, 4)) as Arc<dyn BlobStore>;
    let log = NodeLogStore::new(blobs, "", "released").expect("log");
    Arc::new(NodeLogCommitter::new(
        log,
        1,
        Box::new(Lease),
        Box::new(Lease),
        CommitterConfig {
            window: Duration::ZERO,
            ..Default::default()
        },
    ))
}

fn stats(waiting: usize, done: u64, untracked: u64) -> ReleasedStats {
    ReleasedStats {
        waiting,
        done,
        untracked,
        given_up: 0,
    }
}

fn key(n: u32) -> ShardKey {
    ShardKey::new("uuid-a", n, Some("a"))
}

/// Writes one record of shard `n` under `term`.
fn write(c: &NodeLogCommitter, n: u32, term: i64) {
    c.commit(&key(n), term, &[WalRecord::index("1", "{}", 0, term, 1)])
        .expect("commit");
}

/// A look answering `fate`, counting calls and keeping the last term.
fn looking(released: &Released, fate: Fate) -> (Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let term = Arc::new(AtomicUsize::new(0));
    let (c, t) = (Arc::clone(&calls), Arc::clone(&term));
    assert!(released.set_look(Box::new(move |name, uuid, _, at| {
        assert_eq!((name, uuid), ("a", "uuid-a"));
        c.fetch_add(1, Ordering::SeqCst);
        t.store(usize::try_from(at).unwrap_or(usize::MAX), Ordering::SeqCst);
        fate
    })));
    (calls, term)
}

#[test]
fn a_shard_with_no_runs_is_not_tracked() {
    let released = Released::default();
    released.add(key(0), "a", &committer(), Instant::now());
    assert_eq!(released.stats(), stats(0, 0, 0));
}

#[test]
fn a_done_look_marks_the_runs_published_under_the_term_written() {
    let c = committer();
    write(&c, 0, 7);
    let released = Released::default();
    let (calls, term) = looking(&released, Fate::Done);
    let now = Instant::now();
    released.add(key(0), "a", &c, now);
    assert_eq!(released.stats().waiting, 1);
    assert_eq!(released.pass(now), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(term.load(Ordering::SeqCst), 7);
    assert_eq!(c.last_position(&key(0)), None, "runs marked published");
    assert_eq!(released.stats(), stats(0, 1, 0));
    assert_eq!(released.pass(now), 0, "nothing left to look at");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn a_shard_never_admitted_is_looked_at_with_the_highest_term() {
    let c = committer();
    write(&c, 0, 7);
    c.forget(&key(0));
    let released = Released::default();
    let (_, term) = looking(&released, Fate::Wait);
    let now = Instant::now();
    released.add(key(0), "a", &c, now);
    released.pass(now);
    let most = usize::try_from(i64::MAX).unwrap_or(usize::MAX);
    assert_eq!(term.load(Ordering::SeqCst), most);
}

#[test]
fn an_undecided_look_waits_and_each_wait_doubles_to_the_most() {
    let c = committer();
    write(&c, 0, 3);
    let released = Released::default();
    let (calls, _) = looking(&released, Fate::Wait);
    let mut now = Instant::now();
    released.add(key(0), "a", &c, now);
    let mut wait = FIRST_WAIT;
    for _ in 0..MAX_LOOKS - 1 {
        assert_eq!(released.pass(now), 0);
        let before = calls.load(Ordering::SeqCst);
        let early = now + wait - Duration::from_millis(1);
        released.pass(early);
        assert_eq!(calls.load(Ordering::SeqCst), before, "not due yet");
        now += wait;
        wait = (wait * 2).min(MOST_WAIT);
    }
    assert_eq!(wait, MOST_WAIT);
    assert_eq!(calls.load(Ordering::SeqCst), (MAX_LOOKS - 1) as usize);
    assert!(c.last_position(&key(0)).is_some(), "runs still kept");
    assert_eq!(released.stats(), stats(1, 0, 0));
}

#[test]
fn a_shard_opened_again_is_dropped_and_its_runs_kept() {
    let c = committer();
    write(&c, 0, 3);
    let released = Released::default();
    let (calls, _) = looking(&released, Fate::Done);
    let now = Instant::now();
    released.add(key(0), "a", &c, now);
    released.reopened(&key(0));
    assert_eq!(released.pass(now), 0);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(c.last_position(&key(0)).is_some());
}

#[test]
fn a_shard_opened_again_during_a_look_keeps_its_runs() {
    let c = committer();
    write(&c, 0, 3);
    let released = Arc::new(Released::default());
    let during = Arc::clone(&released);
    assert!(released.set_look(Box::new(move |_, _, shard, _| {
        during.reopened(&key(shard));
        Fate::Done
    })));
    let now = Instant::now();
    released.add(key(0), "a", &c, now);
    assert_eq!(released.pass(now), 0);
    assert!(c.last_position(&key(0)).is_some(), "runs not marked");
    assert_eq!(released.stats(), stats(0, 0, 0), "and not put back");
}

#[test]
fn a_pass_looks_at_no_more_than_its_share() {
    let c = committer();
    let shards = u32::try_from(PER_PASS).unwrap_or(u32::MAX) + 2;
    let released = Released::default();
    let (calls, _) = looking(&released, Fate::Done);
    let now = Instant::now();
    for n in 0..shards {
        write(&c, n, 1);
        released.add(key(n), "a", &c, now);
    }
    assert_eq!(released.pass(now), PER_PASS);
    assert_eq!(released.pass(now), 2);
    assert_eq!(calls.load(Ordering::SeqCst), PER_PASS + 2);
}

#[test]
fn past_the_bound_a_shard_is_counted_untracked() {
    let c = committer();
    let released = Released::default();
    let now = Instant::now();
    let most = u32::try_from(MAX_RELEASED).unwrap_or(u32::MAX);
    // Staged together, so a few blobs hold them all.
    let staged: Vec<_> = (0..=most)
        .map(|n| {
            c.stage(&key(n), 1, &[WalRecord::index("1", "{}", 0, 1, 1)])
                .expect("stage")
        })
        .collect();
    for s in staged.into_iter().flatten() {
        s.wait(&c).expect("wait");
    }
    for n in 0..=most {
        released.add(key(n), "a", &c, now);
    }
    assert_eq!(released.stats(), stats(MAX_RELEASED, 0, 1));
    released.add(key(0), "a", &c, now);
    assert_eq!(
        released.stats(),
        stats(MAX_RELEASED, 0, 1),
        "a shard added again replaces itself"
    );
}

#[test]
fn with_no_look_installed_a_pass_does_nothing() {
    let c = committer();
    write(&c, 0, 1);
    let released = Released::default();
    let now = Instant::now();
    released.add(key(0), "a", &c, now);
    assert_eq!(released.pass(now), 0);
    assert_eq!(released.stats(), stats(1, 0, 0));
    assert!(released.set_look(Box::new(|_, _, _, _| Fate::Wait)));
    assert!(
        !released.set_look(Box::new(|_, _, _, _| Fate::Done)),
        "first look wins"
    );
}

#[test]
fn a_shard_undecided_after_the_most_looks_is_given_up_with_its_runs_kept() {
    let c = committer();
    write(&c, 0, 3);
    let released = Released::default();
    let (calls, _) = looking(&released, Fate::Wait);
    let mut now = Instant::now();
    released.add(key(0), "a", &c, now);
    for _ in 0..MAX_LOOKS + 3 {
        released.pass(now);
        now += MOST_WAIT;
    }
    assert_eq!(calls.load(Ordering::SeqCst), MAX_LOOKS as usize);
    let given = released.stats();
    assert_eq!((given.waiting, given.given_up), (0, 1));
    assert!(c.last_position(&key(0)).is_some(), "runs kept as before");
    assert!(given.json().is_some_and(|j| j.contains("\"given_up\":1")));
    assert_eq!(Released::default().stats().json(), None);
}
