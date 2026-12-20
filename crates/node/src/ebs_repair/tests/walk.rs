//! The repair walk (docs/specs/ebs-repair-walk) over a record, copies and
//! settings held in memory.

// ARITH: test counts and clock values are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::{GRACE, Rig, START};
use crate::ebs_repair::{Copied, Repair, ShardCopy, Walk, WalkRecords, WalkSettings};
use oss_cluster::holdings::Cleared;

mod again;
mod ebs;
mod lost;

type Line = (String, Option<String>);

/// A chunk of a record as a test writes it: its number and lines.
type Chunk<'a> = (usize, &'a [(&'a str, Option<&'a str>)]);

/// A read of every chunk, in [`Record::chunk_reads`].
const ALL: usize = usize::MAX;

/// A record in memory: chunk number to its lines.
#[derive(Default)]
struct Record {
    chunks: Mutex<BTreeMap<usize, Vec<Line>>>,
    chunk_reads: Mutex<Vec<usize>>,
    clears: AtomicUsize,
    live: AtomicBool,
}

impl WalkRecords for Arc<Record> {
    fn lines(&self, _: &str, chunks: Option<&[usize]>) -> Result<Vec<Line>, String> {
        let all = self.chunks.lock().unwrap();
        let mut lines = Vec::new();
        if chunks.is_none() {
            self.chunk_reads.lock().unwrap().push(ALL);
        }
        for (n, chunk) in all.iter() {
            if chunks.is_none_or(|c| c.contains(n)) {
                if chunks.is_some() {
                    self.chunk_reads.lock().unwrap().push(*n);
                }
                lines.extend(chunk.iter().cloned());
            }
        }
        Ok(lines)
    }

    fn clear_some(
        &self,
        _: &str,
        _: &str,
        repaired: &dyn Fn(&str) -> bool,
        chunks: Option<&[usize]>,
    ) -> Result<(Cleared, Vec<usize>), String> {
        self.clears.fetch_add(1, Ordering::SeqCst);
        if self.live.load(Ordering::SeqCst) {
            let live = Cleared {
                live: true,
                ..Cleared::default()
            };
            return Ok((live, Vec::new()));
        }
        let mut all = self.chunks.lock().unwrap();
        let (mut cleared, mut kept) = (Cleared::default(), Vec::new());
        all.retain(|n, lines| {
            if chunks.is_some_and(|c| !c.contains(n)) {
                return true;
            }
            if lines.iter().all(|(key, _)| repaired(key)) {
                cleared.deleted += 1;
                false
            } else {
                cleared.kept += 1;
                kept.push(*n);
                true
            }
        });
        Ok((cleared, kept))
    }
}

/// Copies in memory: each shard's answer, each index's grace.
#[derive(Default)]
struct Copies {
    answers: Mutex<BTreeMap<String, Result<Copied, &'static str>>>,
    graces: Mutex<BTreeMap<String, u64>>,
    /// Indices on node disks.
    disks: Mutex<Vec<String>>,
    /// While set, every index read fails.
    unreadable: Mutex<bool>,
    grace_reads: AtomicUsize,
    copied: Mutex<Vec<String>>,
    /// While set, every copy waits for it to clear.
    hold: Mutex<bool>,
    /// Copies that started.
    entered: AtomicUsize,
    held: Condvar,
}

impl ShardCopy for Arc<Copies> {
    fn index_facts(&self, index: &str) -> Result<(Option<u64>, bool), String> {
        self.grace_reads.fetch_add(1, Ordering::SeqCst);
        if *self.unreadable.lock().unwrap() {
            return Err("unreadable".to_owned());
        }
        let on_disks = self.disks.lock().unwrap().iter().any(|d| d == index);
        Ok((self.graces.lock().unwrap().get(index).copied(), on_disks))
    }

    fn copy_up(&self, index: &str, shard: &str) -> Result<Copied, &'static str> {
        self.entered.fetch_add(1, Ordering::SeqCst);
        let mut hold = self.hold.lock().unwrap();
        while *hold {
            hold = self.held.wait(hold).unwrap();
        }
        drop(hold);
        self.copied.lock().unwrap().push(format!("{index}:{shard}"));
        self.answers
            .lock()
            .unwrap()
            .get(shard)
            .copied()
            .unwrap_or(Ok(Copied::Kept))
    }
}

struct WalkRig {
    rig: Rig,
    record: Arc<Record>,
    copies: Arc<Copies>,
    on: Arc<AtomicBool>,
    ebs: Arc<AtomicBool>,
    give_up: Arc<AtomicI64>,
}

impl WalkRig {
    /// `a` coordinates the loss of `x`, whose record holds `chunks`.
    fn new(chunks: &[Chunk<'_>]) -> Self {
        let rig = Rig::new(&["a", "x"]);
        rig.own("x");
        let record = Arc::new(Record::default());
        for (n, lines) in chunks {
            let lines = lines
                .iter()
                .map(|(k, i)| ((*k).to_owned(), i.map(str::to_owned)))
                .collect();
            record.chunks.lock().unwrap().insert(*n, lines);
        }
        Self {
            rig,
            record,
            copies: Arc::new(Copies::default()),
            on: Arc::new(AtomicBool::new(true)),
            ebs: Arc::new(AtomicBool::new(false)),
            give_up: Arc::new(AtomicI64::new(10 * GRACE)),
        }
    }

    fn repair(&self) -> Repair {
        let (on, ebs, give_up, now) = (
            Arc::clone(&self.on),
            Arc::clone(&self.ebs),
            Arc::clone(&self.give_up),
            Arc::clone(&self.rig.now),
        );
        self.rig.repair("a").walking(Walk {
            fleet: Arc::new(Arc::clone(&self.rig.fleet)),
            records: Arc::new(Arc::clone(&self.record)),
            copy: Arc::new(Arc::clone(&self.copies)),
            settings: Box::new(move || WalkSettings {
                on: on.load(Ordering::SeqCst),
                ebs: ebs.load(Ordering::SeqCst),
                give_up_millis: give_up.load(Ordering::SeqCst),
                width: 2,
            }),
            now: Box::new(move || now.load(Ordering::SeqCst)),
        })
    }

    /// `x` is lost, added, and its grace has passed.
    fn lost(&self, repair: &Repair) {
        repair.tick();
        self.rig.lose("x");
        repair.tick();
        self.rig.now.store(START + 10 + GRACE, Ordering::SeqCst);
    }

    fn pending(&self) -> usize {
        self.rig.records.pending.lock().unwrap().len()
    }

    /// Ticks until no walk runs and the entry's last walk was taken.
    fn settle(&self, repair: &Repair) {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            repair.tick();
            let state = repair.state.lock().unwrap();
            if state.job.is_none() && state.reports.is_empty() {
                return;
            }
            drop(state);
            assert!(Instant::now() < end, "the walk did not end");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn copied(&self) -> Vec<String> {
        let mut copied = self.copies.copied.lock().unwrap().clone();
        copied.sort();
        copied
    }
}

// docs/specs/ebs-repair-walk AC-4
#[test]
fn a_walk_copies_named_shards_clears_gone_and_unnamed_ones_without_a_copy_then_the_record() {
    let walk = WalkRig::new(&[
        (1, &[("u/0", Some("logs")), ("u/1", Some("logs"))]),
        (2, &[("v/0", Some("old")), ("w/0", None)]),
    ]);
    walk.copies
        .answers
        .lock()
        .unwrap()
        .insert("v/0".to_owned(), Ok(Copied::Gone));
    let repair = walk.repair();
    walk.lost(&repair);
    walk.settle(&repair);
    assert_eq!(walk.copied(), ["logs:u/0", "logs:u/1", "old:v/0"]);
    assert!(walk.record.chunks.lock().unwrap().is_empty());
    assert_eq!(walk.pending(), 0, "the entry ends");
    assert_eq!(
        walk.rig.records.clears.load(Ordering::SeqCst),
        0,
        "no clear-all"
    );
    let stats = repair.stats();
    let walked = stats.walk.clone().expect("walk stats");
    assert_eq!(
        (walked.copied, walked.gone, walked.unnamed, walked.walks),
        (2, 1, 1, 1)
    );
    assert_eq!((stats.cleared, stats.chunks_deleted), (1, 2));
    assert!(
        stats
            .json()
            .contains(r#""walk":{"walks":1,"copied":2,"gone":1"#)
    );
}

// docs/specs/ebs-repair-walk AC-4
#[test]
fn a_shard_still_waiting_keeps_its_chunk_and_a_retry_reads_only_that_chunk() {
    let walk = WalkRig::new(&[(1, &[("u/0", Some("logs"))]), (7, &[("u/1", Some("logs"))])]);
    walk.copies
        .answers
        .lock()
        .unwrap()
        .insert("u/1".to_owned(), Err("fleet"));
    let repair = walk.repair();
    walk.lost(&repair);
    walk.settle(&repair);
    assert_eq!(walk.pending(), 1, "the entry stays");
    assert_eq!(
        *walk.record.chunk_reads.lock().unwrap(),
        [ALL],
        "the whole record"
    );
    assert_eq!(
        repair.stats().walk.unwrap().waiting,
        BTreeMap::from([("fleet", 1)])
    );
    walk.copies.answers.lock().unwrap().clear();
    walk.rig.now.fetch_add(3_600_000, Ordering::SeqCst);
    walk.settle(&repair);
    assert_eq!(
        *walk.record.chunk_reads.lock().unwrap(),
        [ALL, 7],
        "only the kept chunk"
    );
    assert_eq!(walk.pending(), 0);
    assert!(walk.record.chunks.lock().unwrap().is_empty());
}

// docs/specs/ebs-repair-walk AC-4
#[test]
fn past_the_give_up_time_a_shard_is_cleared_without_a_copy() {
    let walk = WalkRig::new(&[(1, &[("u/0", Some("logs"))])]);
    walk.give_up.store(5_000, Ordering::SeqCst);
    let repair = walk.repair();
    walk.lost(&repair);
    walk.rig.now.fetch_add(5_000, Ordering::SeqCst);
    walk.settle(&repair);
    assert!(walk.copied().is_empty());
    assert_eq!(walk.pending(), 0);
    assert_eq!(repair.stats().walk.unwrap().gave_up, 1);
}

// docs/specs/ebs-repair-walk AC-4
#[test]
fn with_the_walk_off_the_record_is_cleared_at_once_as_before() {
    let walk = WalkRig::new(&[(1, &[("u/0", Some("logs"))])]);
    walk.on.store(false, Ordering::SeqCst);
    let repair = walk.repair();
    walk.lost(&repair);
    repair.tick();
    assert_eq!(walk.rig.records.clears.load(Ordering::SeqCst), 1);
    assert!(walk.copied().is_empty());
    assert_eq!(walk.record.clears.load(Ordering::SeqCst), 0);
    assert_eq!(walk.pending(), 0);
    assert_eq!(repair.stats().walk, None);
}

// docs/specs/ebs-repair-walk AC-5
#[test]
fn the_walk_runs_off_the_tick() {
    let walk = WalkRig::new(&[(1, &[("u/0", Some("logs"))])]);
    *walk.copies.hold.lock().unwrap() = true;
    let repair = walk.repair();
    walk.lost(&repair);
    for _ in 0..3 {
        repair.tick();
    }
    assert_eq!(repair.stats().waiting, 1, "the tick returns while it walks");
    assert!(walk.copied().is_empty());
    *walk.copies.hold.lock().unwrap() = false;
    walk.copies.held.notify_all();
    walk.settle(&repair);
    assert_eq!(walk.copied(), ["logs:u/0"]);
    assert_eq!(walk.pending(), 0);
}

// docs/specs/ebs-repair-walk AC-5
#[test]
fn a_revival_seen_before_a_batch_stops_the_walk() {
    // Width 2: the second batch is checked after the first copied.
    let walk = WalkRig::new(&[(
        1,
        &[
            ("u/0", Some("logs")),
            ("u/1", Some("logs")),
            ("u/2", Some("logs")),
        ],
    )]);
    *walk.copies.hold.lock().unwrap() = true;
    let repair = walk.repair();
    walk.lost(&repair);
    repair.tick();
    let end = Instant::now() + Duration::from_secs(10);
    while walk.copies.entered.load(Ordering::SeqCst) < 2 {
        assert!(Instant::now() < end, "the first batch did not start");
        std::thread::yield_now();
    }
    // The node's id comes back while the first batch copies.
    let back = super::lease("x", "e-x2", START + 100 * GRACE);
    walk.rig
        .fleet
        .leases
        .lock()
        .unwrap()
        .insert("x".to_owned(), back);
    *walk.copies.hold.lock().unwrap() = false;
    walk.copies.held.notify_all();
    walk.settle(&repair);
    assert_eq!(walk.copied(), ["logs:u/0", "logs:u/1"], "no second batch");
    assert_eq!(
        walk.record.clears.load(Ordering::SeqCst),
        0,
        "nothing cleared"
    );
    assert_eq!(walk.pending(), 0);
    assert_eq!(repair.stats().revived, 1);
}

// docs/specs/ebs-repair-walk AC-6
#[test]
fn a_longer_index_grace_is_waited_and_read_once_and_a_shorter_one_is_clamped() {
    let walk = WalkRig::new(&[
        (1, &[("u/0", Some("slow"))]),
        (2, &[("v/0", Some("quick")), ("v/1", Some("quick"))]),
    ]);
    let slow = u64::try_from(3 * GRACE).unwrap();
    walk.copies
        .graces
        .lock()
        .unwrap()
        .extend([("slow".to_owned(), slow), ("quick".to_owned(), 1)]);
    let repair = walk.repair();
    walk.lost(&repair);
    walk.settle(&repair);
    assert_eq!(
        walk.copied(),
        ["quick:v/0", "quick:v/1"],
        "the cluster grace passed"
    );
    assert_eq!(repair.stats().walk.unwrap().in_grace, 1);
    assert_eq!(walk.pending(), 1);
    walk.rig
        .now
        .store(START + 10 + 3 * GRACE - 1, Ordering::SeqCst);
    walk.settle(&repair);
    assert_eq!(walk.copied().len(), 2, "still in its own grace");
    // The entry's next try after that grace (the backoff after a walk that
    // kept chunks is at most 20 s here).
    walk.rig
        .now
        .store(START + 10 + 3 * GRACE + 20_000, Ordering::SeqCst);
    walk.settle(&repair);
    assert_eq!(walk.copied(), ["quick:v/0", "quick:v/1", "slow:u/0"]);
    assert_eq!(walk.pending(), 0);
    assert_eq!(
        walk.copies.grace_reads.load(Ordering::SeqCst),
        2,
        "once an index"
    );
}
