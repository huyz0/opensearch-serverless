//! Takeovers and the register around a roll (docs/specs/ebs-quorum-roll
//! AC-2, AC-8 to AC-10): a take after a roll, or racing one, replays every
//! acked record of both epochs; a roll's register calls are counted; many
//! rolls with publishing keep the register small.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_blob::{BlobResult, BlobStore, ListPage, RegisterRead, StateStore, SwapOutcome};
use oss_cluster::log_ensemble::Ensembles;
use oss_writer::log::quorum::{Appended, CloseConfig, LogPeer, QuorumConfig, QuorumLog};
use oss_writer::log::{NodeLogTakeover, QuorumSource, TakeoverError};

use super::committer::{CRig, crig};
use super::rig::*;
use crate::common::committer::{rec, shard, window};

const ROLL_AFTER: Duration = Duration::from_millis(150);

fn rolling() -> QuorumConfig {
    QuorumConfig {
        roll_after: ROLL_AFTER,
        ..config()
    }
}

fn epochs_of(r: &Rig) -> Vec<u64> {
    Ensembles::new(r.state.as_ref(), "t/", "w")
        .unwrap()
        .read()
        .unwrap()
        .ensemble
        .epochs
        .iter()
        .map(|e| e.epoch)
        .collect()
}

/// The records of shard 1 a takeover replays, every epoch closed first.
pub(super) fn replayed(r: &CRig) -> Vec<String> {
    let take = NodeLogTakeover::quorum(QuorumSource::new(
        "w",
        Arc::clone(&r.rig.state) as Arc<dyn StateStore>,
        "t/",
        Arc::clone(&r.rig.link) as Arc<dyn LogPeer>,
        CloseConfig {
            seal_timeout: Duration::from_millis(500),
        },
    ));
    let mut got = Vec::new();
    take.for_each_record(&shard(1), |record| {
        got.push(record.id().to_owned());
        Ok::<(), TakeoverError>(())
    })
    .unwrap();
    got
}

/// Commits shard 1 records, one at a time, with the epoch's zone-b peer
/// down, until the committer has rolled and then landed `after` more in
/// the next epoch. Answers the acked ids, the failing peer and the first
/// epoch.
fn commit_across_a_roll(r: &CRig, after: usize) -> (Vec<String>, String, u64) {
    let mut acked = Vec::new();
    let commit = |acked: &mut Vec<String>| {
        let id = format!("d{}", acked.len());
        let seq = i64::try_from(acked.len()).unwrap().saturating_add(1);
        r.committer
            .commit(&shard(1), 1, &[rec(&id, seq)])
            .expect("no window fails across a roll");
        acked.push(id);
    };
    commit(&mut acked);
    let first = *epochs_of(&r.rig).last().unwrap();
    let failing = peers_of(&r.rig, first)
        .into_iter()
        .find(|p| p.starts_with('b'))
        .unwrap();
    // An append acks on the first peer to answer: commit until the
    // zone-b peer holds the first entry, so it fails holding a prefix.
    while !holds(&r.rig, &failing, first, 0) {
        assert!(acked.len() < 64, "the zone-b peer never caught up");
        commit(&mut acked);
        std::thread::sleep(Duration::from_millis(5));
    }
    r.rig.link.set(&failing, Mode::Down);
    let until = Instant::now().checked_add(Duration::from_secs(3)).unwrap();
    while r.committer.quorum_stats().unwrap().rolled == 0 {
        assert!(Instant::now() < until, "no roll");
        commit(&mut acked);
        std::thread::sleep(Duration::from_millis(10));
    }
    for _ in 0..after {
        commit(&mut acked);
    }
    assert!(*epochs_of(&r.rig).last().unwrap() > first);
    (acked, failing, first)
}

#[test]
fn a_take_after_a_roll_replays_both_epochs_after_a_crash() {
    let r = crig(rolling(), window(0));
    let (acked, _, _) = commit_across_a_roll(&r, 3);
    assert_eq!(replayed(&r), acked);
}

#[test]
fn a_take_after_a_roll_reads_the_rolled_epoch_from_the_remaining_peer_alone() {
    let r = crig(rolling(), window(0));
    let (acked, failing, first) = commit_across_a_roll(&r, 3);
    // The writer's zone is lost and the failing peer is still down: of
    // the rolled epoch's replicas only the remaining peer answers.
    r.rig.link.set("w", Mode::Down);
    assert_eq!(r.rig.link.mode(&failing), Mode::Down);
    assert!(peers_of(&r.rig, first).contains(&"w".to_owned()));
    assert_eq!(replayed(&r), acked);
}

#[test]
fn a_take_after_a_roll_passes_over_the_failing_peers_short_prefix() {
    let r = crig(rolling(), window(0));
    let (acked, failing, first) = commit_across_a_roll(&r, 3);
    // The failing peer returns holding only a prefix of the rolled epoch.
    r.rig.link.set(&failing, Mode::Up);
    assert!(holds(&r.rig, &failing, first, 0));
    let last = u64::try_from(acked.len()).unwrap();
    assert!(!holds(&r.rig, &failing, first, last.saturating_sub(4)));
    r.rig.link.set("w", Mode::Down);
    assert_eq!(replayed(&r), acked);
}

#[test]
fn a_take_racing_a_roll_replays_every_record_acked_before_it() {
    let mut rolled_at_take = Vec::new();
    // A take at a fifth of `roll_after` comes before any roll, also when a
    // loaded runner oversleeps the others past theirs.
    for offset_ms in [-120i64, 0, 60, 120, 150, 180, 240] {
        let r = crig(rolling(), window(0));
        let committer = Arc::new(r.committer);
        committer.commit(&shard(1), 1, &[rec("d0", 1)]).unwrap();
        let first = *epochs_of(&r.rig).last().unwrap();
        let failing = peers_of(&r.rig, first)
            .into_iter()
            .find(|p| p.starts_with('b'))
            .unwrap();
        r.rig.link.set(&failing, Mode::Down);
        let acked = Arc::new(Mutex::new(vec!["d0".to_owned()]));
        let stop = Arc::new(AtomicBool::new(false));
        let taking = Arc::new(AtomicBool::new(false));
        let writer = {
            let (committer, acked, stop, taking) = (
                Arc::clone(&committer),
                Arc::clone(&acked),
                Arc::clone(&stop),
                Arc::clone(&taking),
            );
            std::thread::spawn(move || {
                let mut seq = 1i64;
                while !stop.load(Ordering::Relaxed) {
                    let id = format!("d{seq}");
                    seq = seq.saturating_add(1);
                    if committer.commit(&shard(1), 1, &[rec(&id, seq)]).is_ok() {
                        acked.lock().unwrap().push(id);
                    } else if taking.load(Ordering::Relaxed) {
                        // A take follows a predecessor that has stopped: a
                        // node refuses writes once its lease lapses, and its
                        // shards are taken only after that. A writer that
                        // went on would open a new epoch after each close,
                        // and a take gives up on a live writer after a
                        // bounded number of rounds, by design.
                        break;
                    }
                }
            })
        };
        let at = ROLL_AFTER.as_millis() as i64 + offset_ms;
        std::thread::sleep(Duration::from_millis(u64::try_from(at).unwrap()));
        let before: Vec<String> = acked.lock().unwrap().clone();
        rolled_at_take.push(committer.quorum_stats().unwrap().rolled);
        taking.store(true, Ordering::Relaxed);
        let take = NodeLogTakeover::quorum(QuorumSource::new(
            "w",
            Arc::clone(&r.rig.state) as Arc<dyn StateStore>,
            "t/",
            Arc::clone(&r.rig.link) as Arc<dyn LogPeer>,
            CloseConfig {
                seal_timeout: Duration::from_millis(500),
            },
        ));
        let mut got = Vec::new();
        take.for_each_record(&shard(1), |record| {
            got.push(record.id().to_owned());
            Ok::<(), TakeoverError>(())
        })
        .unwrap();
        stop.store(true, Ordering::Relaxed);
        writer.join().unwrap();
        // Every record acked before the take began is replayed, in order;
        // whatever else is replayed was sent.
        assert_eq!(
            got.get(..before.len()),
            Some(&before[..]),
            "at {offset_ms:+} ms"
        );
        let sent = acked.lock().unwrap().len().saturating_add(64);
        assert!(got.len() <= sent);
    }
    // Takes began both before a roll and after one.
    assert!(rolled_at_take.contains(&0), "{rolled_at_take:?}");
    assert!(rolled_at_take.iter().any(|n| *n > 0), "{rolled_at_take:?}");
}

/// A register counting reads and writes.
struct Counting {
    inner: Arc<dyn StateStore>,
    reads: AtomicU64,
    writes: AtomicU64,
}

impl Counting {
    fn counts(&self) -> (u64, u64) {
        (
            self.reads.load(Ordering::Relaxed),
            self.writes.load(Ordering::Relaxed),
        )
    }
}

impl StateStore for Counting {
    fn max_value(&self) -> usize {
        self.inner.max_value()
    }

    fn read(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.inner.read(key, buf)
    }

    fn swap(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.writes.fetch_add(1, Ordering::Relaxed);
        self.inner.swap(key, expected, value)
    }

    fn create(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.writes.fetch_add(1, Ordering::Relaxed);
        self.inner.create(key, value)
    }

    fn delete(&self, key: &str, expected: u64) -> BlobResult<bool> {
        self.writes.fetch_add(1, Ordering::Relaxed);
        self.inner.delete(key, expected)
    }

    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        // LIST: passed through for the trait; the log never lists.
        self.inner.list(prefix, start_after, max_keys, visit)
    }
}

#[test]
fn a_roll_and_the_open_after_it_make_two_register_reads_and_two_writes() {
    let r = rig(rolling());
    let register = Arc::new(Counting {
        inner: Arc::clone(&r.state) as Arc<dyn StateStore>,
        reads: AtomicU64::new(0),
        writes: AtomicU64::new(0),
    });
    let log = QuorumLog::new(
        "w",
        "t/",
        Arc::clone(&register) as Arc<dyn StateStore>,
        Box::new(FleetRef(Arc::clone(&r.fleet))),
        Arc::clone(&r.link) as Arc<dyn LogPeer>,
        Box::new(Own(Arc::clone(&r.own))),
        rolling(),
    );
    let first = log.open_epoch().unwrap();
    assert_eq!(log.append(first, 0, 0, &frame(0)), Appended::Landed);
    let failing = peers_of(&r, first)
        .into_iter()
        .find(|p| p.starts_with('b'))
        .unwrap();
    r.link.set(&failing, Mode::Down);
    let at_start = register.counts();
    let until = Instant::now().checked_add(Duration::from_secs(3)).unwrap();
    let mut n = 1;
    loop {
        assert!(Instant::now() < until, "no roll");
        match log.append(first, n, 0, &frame(n)) {
            Appended::Landed => {}
            Appended::Rolled => break,
            other => panic!("{other:?}"),
        }
        n = n.saturating_add(1);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(register.counts(), at_start, "the roll itself reads nothing");
    assert!(log.open_epoch().unwrap() > first);
    let (reads, writes) = register.counts();
    assert_eq!(
        (
            reads.saturating_sub(at_start.0),
            writes.saturating_sub(at_start.1)
        ),
        (2, 2)
    );
}

#[test]
fn many_rolls_with_publishing_forget_each_rolled_epoch() {
    let r = crig(rolling(), window(0));
    let mut seq = 0i64;
    let mut commit = || {
        seq = seq.saturating_add(1);
        let at = r
            .committer
            .commit(&shard(1), 1, &[rec(&format!("d{seq}"), seq)])
            .expect("no window fails across a roll")
            .unwrap();
        r.committer.on_published(&shard(1), at);
    };
    commit();
    let puts = r.store.meter().total();
    let until = Instant::now().checked_add(Duration::from_secs(20)).unwrap();
    let mut failing = String::new();
    let mut most_epochs = 0;
    while r.committer.quorum_stats().unwrap().rolled < 6 {
        assert!(Instant::now() < until, "too few rolls");
        let current = *epochs_of(&r.rig).last().unwrap();
        let b = peers_of(&r.rig, current)
            .into_iter()
            .find(|p| p.starts_with('b'))
            .unwrap();
        if b != failing {
            // The last failing peer is back; this epoch's b peer fails.
            r.rig.link.set(&failing, Mode::Up);
            r.rig.link.set(&b, Mode::Down);
            failing = b;
        }
        commit();
        most_epochs = most_epochs.max(epochs_of(&r.rig).len());
        std::thread::sleep(Duration::from_millis(5));
    }
    let stats = r.committer.quorum_stats().unwrap();
    assert!(
        stats.forgotten >= stats.rolled.saturating_sub(1),
        "{stats:?}"
    );
    assert!(most_epochs <= 3, "register held {most_epochs} epochs");
    assert_eq!(
        r.store.meter().total(),
        puts,
        "nothing on the node log's store"
    );
}
