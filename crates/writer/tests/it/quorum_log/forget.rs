//! This process's complete epochs forgotten in the register
//! (docs/specs/ebs-quorum-upkeep U1, AC-1, AC-2): an epoch whose runs are
//! all published goes with the next open or a write of its own; one
//! holding a run stays; deposing still works after many forgets.

use std::sync::Arc;

use oss_blob::StateStore;
use oss_cluster::log_ensemble::Ensembles;
use oss_format::EnsembleState;
use oss_writer::log::quorum::{Appended, LogPeer, OpenRefusal, QuorumConfig, QuorumLog};
use oss_writer::log::{CommitError, Position};

use super::committer::crig;
use super::rig::*;
use crate::common::committer::{rec, shard, window};

fn epochs(r: &Rig) -> Vec<(u64, EnsembleState)> {
    Ensembles::new(r.state.as_ref(), "t/", "w")
        .unwrap()
        .read()
        .unwrap()
        .ensemble
        .epochs
        .iter()
        .map(|e| (e.epoch, e.state))
        .collect()
}

fn at(epoch: u64, ordinal: u64) -> Position {
    Position { epoch, ordinal }
}

/// Ends the committer's epoch 1 with shard 1 landed at (1, 0) and shard
/// 2's window failed (peers down, one unknown append ends the epoch).
fn end_first_epoch(r: &super::committer::CRig) {
    assert_eq!(
        r.committer.commit(&shard(1), 1, &[rec("a", 1)]).unwrap(),
        Some(at(1, 0))
    );
    let peers = peers_of(&r.rig, 1);
    for p in &peers[1..] {
        r.rig.link.set(p, Mode::Down);
    }
    assert!(matches!(
        r.committer.commit(&shard(2), 1, &[rec("b", 1)]),
        Err(CommitError::Quorum(_))
    ));
    for p in &peers[1..] {
        r.rig.link.set(p, Mode::Up);
    }
}

fn ending() -> QuorumConfig {
    QuorumConfig {
        max_unknown: 1,
        ..config()
    }
}

#[test]
fn an_ended_epoch_whose_runs_are_all_published_is_forgotten_by_the_next_open() {
    let r = crig(ending(), window(0));
    end_first_epoch(&r);
    r.committer.on_published(&shard(1), at(1, 0));
    r.committer.on_published(&shard(2), at(1, 1));
    assert_eq!(
        r.committer.commit(&shard(3), 1, &[rec("c", 1)]).unwrap(),
        Some(at(2, 0))
    );
    assert_eq!(epochs(&r.rig), vec![(2, EnsembleState::Open)]);
    let stats = r.committer.quorum_stats().unwrap();
    assert_eq!((stats.closed, stats.forgotten), (1, 1));
}

#[test]
fn an_epoch_holding_an_unpublished_run_stays_until_its_shard_publishes() {
    let r = crig(ending(), window(0));
    end_first_epoch(&r);
    r.committer.on_published(&shard(2), at(1, 1));
    r.committer.commit(&shard(3), 1, &[rec("c", 1)]).unwrap();
    // Shard 1's run at (1, 0) is unpublished: epoch 1 stays.
    assert_eq!(r.committer.quorum_upkeep(), 0);
    assert_eq!(epochs(&r.rig).len(), 2);
    assert_eq!(epochs(&r.rig)[0].0, 1);
    r.committer.on_published(&shard(1), at(1, 0));
    // No open comes: the upkeep writes the forget on its own; the open
    // epoch 2, the register's highest, stays.
    assert_eq!(r.committer.quorum_upkeep(), 1);
    assert_eq!(epochs(&r.rig), vec![(2, EnsembleState::Open)]);
    assert_eq!(r.committer.quorum_upkeep(), 0);
    assert_eq!(
        r.committer.commit(&shard(3), 1, &[rec("c", 2)]).unwrap(),
        Some(at(2, 1))
    );
}

#[test]
fn a_standalone_forget_waits_for_the_idle_time_after_an_open() {
    let r = crig(
        QuorumConfig {
            forget_idle: std::time::Duration::from_secs(3600),
            ..ending()
        },
        window(0),
    );
    end_first_epoch(&r);
    r.committer.on_published(&shard(2), at(1, 1));
    r.committer.commit(&shard(3), 1, &[rec("c", 1)]).unwrap();
    r.committer.on_published(&shard(1), at(1, 0));
    assert_eq!(r.committer.quorum_upkeep(), 0);
    assert_eq!(epochs(&r.rig).len(), 2);
}

/// A second process of node `w` over the same register and replicas.
fn restarted(r: &Rig) -> QuorumLog {
    QuorumLog::new(
        "w",
        "t/",
        Arc::clone(&r.state) as Arc<dyn StateStore>,
        Box::new(FleetRef(Arc::clone(&r.fleet))),
        Arc::clone(&r.link) as Arc<dyn LogPeer>,
        Box::new(Own(Arc::clone(&r.own))),
        config(),
    )
}

/// What each replica's node upkeep does (U2): the epochs the register no
/// longer lists dropped.
fn replicas_forget(r: &Rig) {
    let read = Ensembles::new(r.state.as_ref(), "t/", "w")
        .unwrap()
        .read()
        .unwrap();
    let listed: Vec<u64> = read.ensemble.epochs.iter().map(|e| e.epoch).collect();
    for node in ["w", "a2", "b1", "b2", "c1"] {
        r.link
            .replica(node)
            .forget("w", read.ensemble.floor, &listed)
            .unwrap();
    }
}

#[test]
fn a_hundred_ended_epochs_with_entries_keep_opening_and_deposing_still_works() {
    let r = rig(config());
    for n in 1..=100u64 {
        let epoch = r.log.open_epoch().unwrap();
        assert_eq!(epoch, n);
        assert_eq!(r.log.append(epoch, 0, 0, &frame(0)), Appended::Landed);
        r.log.abandon("ended for the test");
        r.log.note_complete(&[epoch]);
        replicas_forget(&r);
    }
    assert_eq!(r.log.stats().forgotten, 99);
    assert!(epochs(&r).len() <= 2, "{:?}", epochs(&r));
    // Another process of `w` closes epoch 100 and opens 101: the old one
    // finds it above its own and stops.
    let again = restarted(&r);
    assert_eq!(again.open_epoch(), Ok(101));
    let Err(OpenRefusal::Terminal(why)) = r.log.open_epoch() else {
        panic!("deposed");
    };
    assert!(why.contains("deposed"), "{why}");
}

#[test]
fn another_processs_epoch_is_never_forgotten_by_this_one() {
    let r = rig(config());
    let first = r.log.open_epoch().unwrap();
    assert_eq!(r.log.append(first, 0, 0, &frame(0)), Appended::Landed);
    let again = restarted(&r);
    assert_eq!(again.open_epoch(), Ok(2));
    again.abandon("ended for the test");
    // Epoch 1 is closed but the earlier process's: not this one's to drop.
    again.note_complete(&[1, 2]);
    assert_eq!(again.open_epoch(), Ok(3));
    let left: Vec<u64> = epochs(&r).iter().map(|e| e.0).collect();
    assert_eq!(left, vec![1, 3]);
}

#[test]
fn a_deposed_process_ends_its_log_and_forgets_nothing() {
    let r = rig(config());
    assert_eq!(r.log.open_epoch(), Ok(1));
    r.log.abandon("ended for the test");
    assert_eq!(r.log.open_epoch(), Ok(2));
    r.log.note_complete(&[1]);
    let again = restarted(&r);
    assert_eq!(again.open_epoch(), Ok(3));
    // The try swaps on a stale register, conflicts, and finds the newer
    // process's epoch 3 in the answer: the log stops at once.
    assert_eq!(r.log.forget_due(), 0);
    assert!(r.log.stats().terminal);
    assert_eq!(r.log.forget_due(), 0);
    let left: Vec<u64> = epochs(&r).iter().map(|e| e.0).collect();
    assert_eq!(left, vec![1, 2, 3]);
    assert_eq!(r.log.stats().forgotten, 0);
    let Err(OpenRefusal::Terminal(why)) = r.log.open_epoch() else {
        panic!("deposed");
    };
    assert!(why.contains("deposed"), "{why}");
}
