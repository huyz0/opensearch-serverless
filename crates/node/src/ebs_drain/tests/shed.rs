//! docs/specs/ebs-accept EA-vi design S: past the high mark, idle hybrid
//! shards go first, then a shard kept on node disks drops its superseded
//! sets, and is let go only once other holders keep its commit, never
//! when answered since it was listed or written by this node.

// ARITH: test sizes and counts are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::atomic::AtomicBool;

use super::super::{BACKOFF_MOST, MAX_COPY_FIRST, ShedBackoff, ShedHeld, ShedPass};
use super::*;

const IDLE: Duration = Duration::from_secs(75);

fn on_disks(generation: u64) -> Look {
    Look::Commit {
        term: 1,
        generation,
        files: files(2),
        on_disks: Some(Arc::from(vec!["c1".to_owned()])),
    }
}

/// The held shards of a [`FakeHeld`], each kept on node disks, with the
/// disk's answers in turn (the last one kept) and the hybrid shards left.
struct FakeShed {
    held: Arc<FakeHeld>,
    high: Mutex<VecDeque<bool>>,
    hybrid: AtomicUsize,
    touched: AtomicBool,
    dropped: Mutex<Vec<(String, u64)>>,
}

impl FakeShed {
    fn over(held: &Arc<FakeHeld>, high: &[bool]) -> Self {
        Self {
            held: Arc::clone(held),
            high: Mutex::new(high.iter().copied().collect()),
            hybrid: AtomicUsize::new(0),
            touched: AtomicBool::new(false),
            dropped: Mutex::default(),
        }
    }
}

impl ShedHeld for FakeShed {
    fn past_high(&self) -> bool {
        let mut high = self.high.lock().unwrap();
        if high.len() > 1 {
            high.pop_front().unwrap()
        } else {
            *high.front().unwrap()
        }
    }

    fn shed_hybrid(&self, _: Duration, _: Instant, _: Instant) -> bool {
        self.hybrid
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
    }

    fn idle_on_disks(
        &self,
        _: (Duration, Instant, Instant),
        max: usize,
    ) -> Vec<(String, Option<Arc<str>>)> {
        let mut shards = self.held.held_shards();
        shards.truncate(max);
        shards
    }

    fn kept(&self, shard: &str) -> Vec<(u64, u64)> {
        self.held
            .sets_from(shard, 0)
            .into_iter()
            .map(|(k, _)| (k.term, k.generation))
            .collect()
    }

    fn drop_superseded(&self, shard: &str, generation: u64) -> bool {
        let mut shards = self.held.shards.lock().unwrap();
        let sets = &mut shards.get_mut(shard).unwrap().1;
        let before = sets.len();
        sets.retain(|(k, _)| k.generation >= generation);
        self.dropped
            .lock()
            .unwrap()
            .push((shard.to_owned(), generation));
        sets.len() < before
    }

    fn shed_copied(&self, shard: &str, _: Instant) -> bool {
        if self.touched.load(Ordering::SeqCst) {
            return false;
        }
        self.held.release_held(shard);
        true
    }
}

/// A drain over `shards` (each of `logs`, keeping a set at (1, 5)), every
/// register naming `look`, over node disks alone.
fn shedding(
    shards: &[&str],
    look: Look,
    link: &Arc<Link>,
) -> (Run, Arc<FakeHeld>, Arc<FakeCommits>) {
    let held = FakeHeld::with(
        &shards
            .iter()
            .map(|s| (*s, Some("logs")))
            .collect::<Vec<_>>(),
    );
    let mut looks = Vec::new();
    for shard in shards {
        held.keep(shard, (1, 5), files(2));
        looks.push((shard.split('/').next().unwrap(), vec![look.clone()]));
    }
    let commits = FakeCommits::with(&looks);
    let run = drain(
        &held,
        FakeQuiet::quiet(),
        &commits,
        &Arc::default(),
        link,
        (2, 2),
        false,
    );
    (run, held, commits)
}

fn pass(run: &Run, shed: &FakeShed) -> ShedPass {
    run.drain
        .shed_pass(shed, (IDLE, Instant::now()), &Instant::now)
}

#[test]
fn past_high_a_shard_on_node_disks_goes_only_after_other_holders_keep_it() {
    let link = Link::confirming();
    let (run, held, commits) = shedding(&["u1/0"], on_disks(5), &link);
    let shed = FakeShed::over(&held, &[true]);
    let done = pass(&run, &shed);
    assert_eq!((done.copied, done.looked), (1, 1), "{done:?}");
    // The pass's look, and the keep's look before and after its asks.
    assert_eq!(commits.reads.load(Ordering::SeqCst), 3);
    assert_eq!(held.released(), ["u1/0"]);
    assert_eq!(
        link.keys(),
        [(1, 5)],
        "the register's commit, kept elsewhere"
    );
    assert!(
        link.sent().iter().all(|(node, _)| node != "d"),
        "this node is never asked"
    );
}

#[test]
fn too_few_holders_keep_the_shard_and_say_why() {
    let link = Link::new(Box::new(|_, _| {
        CopyConfirmResponse::Refused(Refusal::NoRoom)
    }));
    let (run, held, _) = shedding(&["u1/0"], on_disks(5), &link);
    let done = pass(&run, &FakeShed::over(&held, &[true]));
    assert_eq!(done.copied, 0);
    assert_eq!(done.waiting.get(&Waiting::Fleet), Some(&1), "{done:?}");
    assert!(held.released().is_empty());
}

#[test]
fn superseded_sets_go_first_and_under_high_nothing_is_copied() {
    let link = Link::confirming();
    let (run, held, _) = shedding(&["u1/0"], on_disks(5), &link);
    held.keep("u1/0", (1, 4), files(3));
    // Past high before the hybrid shed, before the list, at the shard;
    // under it once the superseded set is gone.
    let shed = FakeShed::over(&held, &[true, true, true, false]);
    let done = pass(&run, &shed);
    assert_eq!(done.superseded, 1, "{done:?}");
    assert_eq!(done.copied, 0);
    assert!(link.sent().is_empty(), "no holder asked");
    assert_eq!(shed.kept("u1/0"), [(1, 5)], "the register's commit kept");
    assert!(held.released().is_empty());
}

#[test]
fn a_shard_not_keeping_its_registers_commit_drops_nothing() {
    let link = Link::confirming();
    let (run, held, _) = shedding(&["u1/0"], on_disks(6), &link);
    let shed = FakeShed::over(&held, &[true]);
    let done = pass(&run, &shed);
    assert_eq!(done.superseded, 0, "{done:?}");
    assert!(shed.dropped.lock().unwrap().is_empty());
    // Copied first: the register's commit and the set this node keeps
    // above nothing (5 is below 6, not asked).
    assert_eq!(link.keys(), [(1, 6)]);
    assert_eq!(done.copied, 1);
}

#[test]
fn a_shard_answered_since_it_was_listed_is_kept() {
    let link = Link::confirming();
    let (run, held, _) = shedding(&["u1/0"], on_disks(5), &link);
    let shed = FakeShed::over(&held, &[true]);
    shed.touched.store(true, Ordering::SeqCst);
    let done = pass(&run, &shed);
    assert_eq!((done.copied, done.touched), (0, 1), "{done:?}");
    assert!(held.released().is_empty());
}

#[test]
fn a_shard_this_node_writes_is_never_asked_about_or_shed() {
    let link = Link::confirming();
    let (run, held, _) = shedding(&["u1/0"], on_disks(5), &link);
    assert!(run.drain.set_writes(Box::new(|_, _| true)));
    let done = pass(&run, &FakeShed::over(&held, &[true]));
    assert_eq!(done.waiting.get(&Waiting::Writer), Some(&1), "{done:?}");
    assert!(link.sent().is_empty());
    assert!(held.released().is_empty());
}

#[test]
fn hybrid_shards_go_first_and_under_high_none_on_node_disks_is_looked_at() {
    let link = Link::confirming();
    let (run, held, _) = shedding(&["u1/0"], on_disks(5), &link);
    // Past high for two hybrid sheds, then under.
    let shed = FakeShed::over(&held, &[true, true, false]);
    shed.hybrid.store(5, Ordering::SeqCst);
    let done = pass(&run, &shed);
    assert_eq!(done.hybrid, 2, "{done:?}");
    assert_eq!(shed.hybrid.load(Ordering::SeqCst), 3);
    assert!(link.sent().is_empty());
    assert!(held.released().is_empty());
}

#[test]
fn a_pass_copies_at_most_a_few_shards_and_a_started_drain_sheds_none() {
    let link = Link::confirming();
    let (run, held, _) = shedding(&["u1/0", "u2/0", "u3/0"], on_disks(5), &link);
    let done = pass(&run, &FakeShed::over(&held, &[true]));
    assert_eq!(done.copied, MAX_COPY_FIRST, "{done:?}");
    assert_eq!(held.released().len(), MAX_COPY_FIRST);
    let (run, held, _) = shedding(&["u1/0"], on_disks(5), &link);
    run.drain.started.store(true, Ordering::SeqCst);
    let shed = FakeShed::over(&held, &[true]);
    shed.hybrid.store(1, Ordering::SeqCst);
    assert_eq!(pass(&run, &shed), ShedPass::default());
    assert_eq!(shed.hybrid.load(Ordering::SeqCst), 1);
    assert!(held.released().is_empty());
}

#[test]
fn a_set_at_the_registers_generation_but_another_term_drops_nothing() {
    let link = Link::confirming();
    let (run, held, _) = shedding(&["u1/0"], on_disks(5), &link);
    held.keep("u1/0", (1, 4), files(3));
    held.shards
        .lock()
        .unwrap()
        .get_mut("u1/0")
        .unwrap()
        .1
        .retain(|(k, _)| k.generation != 5);
    held.keep("u1/0", (2, 5), files(2));
    let shed = FakeShed::over(&held, &[true]);
    let done = pass(&run, &shed);
    assert_eq!(done.superseded, 0, "{done:?}");
    assert!(shed.dropped.lock().unwrap().is_empty());
}

#[test]
fn a_shard_taken_to_write_while_it_was_copied_is_kept() {
    let link = Link::confirming();
    let (run, held, _) = shedding(&["u1/0"], on_disks(5), &link);
    let answers = Arc::new(Mutex::new(VecDeque::from([false, true])));
    let read = Arc::clone(&answers);
    assert!(run.drain.set_writes(Box::new(move |_, _| {
        let mut answers = read.lock().unwrap();
        if answers.len() > 1 {
            answers.pop_front().unwrap()
        } else {
            *answers.front().unwrap()
        }
    })));
    let done = pass(&run, &FakeShed::over(&held, &[true]));
    assert!(!link.sent().is_empty(), "asked before it was taken");
    assert_eq!(done.waiting.get(&Waiting::Writer), Some(&1), "{done:?}");
    assert!(held.released().is_empty());
}

#[test]
fn passes_that_shed_nothing_wait_longer_each_time_up_to_a_bound() {
    let first = Duration::from_secs(10);
    let mut backoff = ShedBackoff::new(first);
    let t = Instant::now();
    assert!(backoff.due(t));
    // A pass that read no register leaves the wait alone.
    backoff.after(&ShedPass::default(), t);
    assert!(backoff.due(t));
    let nothing = ShedPass {
        looked: 1,
        ..ShedPass::default()
    };
    backoff.after(&nothing, t);
    assert!(!backoff.due(t + first - Duration::from_millis(1)));
    assert!(backoff.due(t + first));
    let t = t + first;
    backoff.after(&nothing, t);
    assert!(!backoff.due(t + first), "doubled");
    assert!(backoff.due(t + 2 * first));
    let mut t = t;
    for _ in 0..20 {
        backoff.after(&nothing, t);
        t += BACKOFF_MOST;
    }
    backoff.after(&nothing, t);
    assert!(backoff.due(t + BACKOFF_MOST), "bounded");
    // A pass that let something go, or the disk under high: at once.
    let shed = ShedPass {
        copied: 1,
        ..ShedPass::default()
    };
    backoff.after(&shed, t);
    assert!(backoff.due(t));
    backoff.after(&nothing, t);
    assert!(!backoff.due(t + Duration::from_secs(1)));
    assert!(backoff.due(t + first), "back to the first wait");
    backoff.after(&nothing, t);
    backoff.under_high();
    assert!(backoff.due(t));
}
