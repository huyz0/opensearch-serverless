//! A dead writer's quorum log forgotten by its reaper
//! (docs/specs/ebs-quorum-upkeep U3): the closed epochs of the register as
//! the fence read it, by one swap that a register moved since makes
//! conflict; and a reader holding an earlier fence finds a forgotten epoch
//! published instead of failing.

use std::sync::Arc;
use std::time::Duration;

use oss_blob::StateStore;
use oss_cluster::log_ensemble::Ensembles;
use oss_format::{EnsembleFragment, EnsembleReplica, EnsembleState};
use oss_writer::log::quorum::{CloseConfig, LogPeer};
use oss_writer::log::{Forgot, NodeLogTakeover, QuorumSource, TakeoverError};

use super::committer::{CRig, crig};
use super::rig::*;
use crate::common::committer::{rec, shard, window};

fn successor(r: &CRig) -> NodeLogTakeover {
    NodeLogTakeover::quorum(QuorumSource::new(
        "w",
        Arc::clone(&r.rig.state) as Arc<dyn StateStore>,
        "t/",
        Arc::clone(&r.rig.link) as Arc<dyn LogPeer>,
        CloseConfig {
            seal_timeout: Duration::from_millis(500),
        },
    ))
}

fn roomy() -> oss_writer::log::quorum::QuorumConfig {
    oss_writer::log::quorum::QuorumConfig {
        ack_timeout: Duration::from_secs(5),
        ..config()
    }
}

fn ensembles(r: &CRig) -> Ensembles<'_> {
    Ensembles::new(r.rig.state.as_ref(), "t/", "w").unwrap()
}

fn epochs(r: &CRig) -> Vec<(u64, EnsembleState)> {
    ensembles(r)
        .read()
        .unwrap()
        .ensemble
        .epochs
        .iter()
        .map(|e| (e.epoch, e.state))
        .collect()
}

/// Another process of `w` opening the next epoch, as a register write.
fn open_another(r: &CRig) {
    let e = ensembles(r);
    let read = e.read().unwrap();
    let fragment = EnsembleFragment {
        first: 0,
        replicas: vec![EnsembleReplica {
            node_id: "w".into(),
            incarnation: [5; 16],
        }],
    };
    e.open(&read, [77; 16], fragment).unwrap();
}

/// Epoch 1 closed empty by an earlier process, then the committer's
/// three windows in epoch 2: shard 1 `a`, shard 2 `b`, shard 1 `c`.
fn two_epochs(r: &CRig) {
    let e = ensembles(r);
    let read = e.read().unwrap();
    let fragment = EnsembleFragment {
        first: 0,
        replicas: vec![EnsembleReplica {
            node_id: "w".into(),
            incarnation: [4; 16],
        }],
    };
    let read = e.open(&read, [66; 16], fragment).unwrap();
    e.close(&read, 1, &[66; 16], None).unwrap();
    r.committer.commit(&shard(1), 1, &[rec("a", 1)]).unwrap();
    r.committer.commit(&shard(2), 1, &[rec("b", 1)]).unwrap();
    r.committer.commit(&shard(1), 1, &[rec("c", 2)]).unwrap();
}

#[test]
fn a_fenced_log_forgets_its_closed_epochs_but_the_highest() {
    let r = crig(roomy(), window(0));
    two_epochs(&r);
    r.rig.link.set("w", Mode::Down);
    let t = successor(&r);
    t.fence_all().unwrap();
    let judged = t.fenced_generation().unwrap();
    assert_eq!(
        epochs(&r),
        [
            (1, EnsembleState::Closed(None)),
            (2, EnsembleState::Closed(Some(2)))
        ]
    );
    assert_eq!(
        t.forget_fenced(judged).unwrap(),
        Some(Forgot {
            floor: 2,
            listed: vec![2]
        })
    );
    assert_eq!(epochs(&r), [(2, EnsembleState::Closed(Some(2)))]);
    // The fence is spent: a forget needs a new one.
    assert!(t.forget_fenced(judged).is_err());
    assert_eq!(t.fenced_generation(), None);
}

#[test]
fn a_register_moved_since_the_fence_is_never_written_over() {
    let r = crig(roomy(), window(0));
    two_epochs(&r);
    r.rig.link.set("w", Mode::Down);
    let t = successor(&r);
    t.fence_all().unwrap();
    let judged = t.fenced_generation().unwrap();
    open_another(&r);
    let before = epochs(&r);
    assert_eq!(before.len(), 3);
    assert!(t.forget_fenced(judged).unwrap().is_none(), "conflicts");
    assert_eq!(epochs(&r), before);
    // The spent fence is dropped: the next one reads the register afresh
    // and finds the epoch opened since (closed here, as nobody serves it).
    let newest = before.last().unwrap().0;
    let e = ensembles(&r);
    let read = e.read().unwrap();
    e.close(&read, newest, &[77; 16], None).unwrap();
    assert!(t.ends().unwrap().contains_key(&newest));
}

#[test]
fn a_forget_judged_on_one_fence_never_lands_on_a_newer_one() {
    let r = crig(roomy(), window(0));
    two_epochs(&r);
    r.rig.link.set("w", Mode::Down);
    let t = successor(&r);
    t.fence_all().unwrap();
    let judged = t.fenced_generation().unwrap();
    // The node comes back, opens epoch 3 and then 4 (3 closed empty here,
    // as nobody serves it); a take sharing the reader fences it afresh.
    open_another(&r);
    let e = ensembles(&r);
    let read = e.read().unwrap();
    e.close(&read, 3, &[77; 16], None).unwrap();
    let read = e.read().unwrap();
    let fragment = EnsembleFragment {
        first: 0,
        replicas: vec![EnsembleReplica {
            node_id: "w".into(),
            incarnation: [5; 16],
        }],
    };
    let read = e.open(&read, [78; 16], fragment).unwrap();
    e.close(&read, 4, &[78; 16], None).unwrap();
    t.refresh().unwrap();
    t.fence_all().unwrap();
    let newer = t.fenced_generation().unwrap();
    assert_ne!(newer, judged);
    let before = epochs(&r);
    assert_eq!(before.len(), 4);
    // Epoch 3, closed and not the highest, was never judged: kept.
    assert!(t.forget_fenced(judged).unwrap().is_none());
    assert_eq!(epochs(&r), before);
    // The newer fence is its holder's, still there.
    assert_eq!(t.fenced_generation(), Some(newer));
}

#[test]
fn a_reader_fenced_before_a_forget_finds_the_forgotten_epoch_published() {
    let r = crig(roomy(), window(0));
    r.committer.commit(&shard(1), 1, &[rec("a", 1)]).unwrap();
    r.committer.commit(&shard(2), 1, &[rec("b", 1)]).unwrap();
    r.committer.commit(&shard(1), 1, &[rec("c", 2)]).unwrap();
    r.rig.link.set("w", Mode::Down);
    let early = successor(&r);
    early.fence_all().unwrap();
    // Epoch 1's shards were published by a successor; a newer process of
    // `w` opened epoch 2; epoch 1 is forgotten and every replica drops it.
    open_another(&r);
    let read = ensembles(&r).read().unwrap();
    let after = ensembles(&r)
        .forget(&read, &[(1, read.epoch(1).unwrap().opener)])
        .unwrap();
    assert!(after.epoch(1).is_none());
    let listed: Vec<u64> = after.ensemble.epochs.iter().map(|e| e.epoch).collect();
    for node in ["w", "a2", "b1", "b2", "c1"] {
        r.rig
            .link
            .replica(node)
            .forget("w", after.ensemble.floor, &listed)
            .unwrap();
    }
    let mut ids = Vec::new();
    early
        .for_each_record(&shard(2), |rec| {
            ids.push(rec.id().to_owned());
            Ok::<(), TakeoverError>(())
        })
        .unwrap();
    assert!(ids.is_empty(), "{ids:?}");
}

#[test]
fn an_epoch_the_register_still_lists_and_no_replica_serves_fails_the_read() {
    let r = crig(roomy(), window(0));
    r.committer.commit(&shard(1), 1, &[rec("a", 1)]).unwrap();
    r.committer.commit(&shard(2), 1, &[rec("b", 1)]).unwrap();
    r.committer.commit(&shard(1), 1, &[rec("c", 2)]).unwrap();
    r.rig.link.set("w", Mode::Down);
    let early = successor(&r);
    early.fence_all().unwrap();
    // Nobody forgot epoch 1: unserved, it is never taken as published.
    for node in ["a2", "b1", "b2", "c1"] {
        r.rig.link.set(node, Mode::Down);
    }
    let read = early.for_each_record(&shard(2), |_| Ok::<(), TakeoverError>(()));
    assert!(read.is_err(), "{read:?}");
}

#[test]
fn a_forget_by_another_hand_keeps_the_live_epoch_tracked_and_rereads_the_register() {
    let r = crig(roomy(), window(0));
    assert_eq!(r.committer.quorum_settling(), None, "nothing read yet");
    two_epochs(&r);
    // As this process last read it: epoch 1 closed below the live epoch 2.
    assert_eq!(r.committer.quorum_settling(), Some(1));
    let held = r.committer.last_position(&shard(1)).unwrap();
    assert_eq!(held.epoch, 2);
    // A coverage pass forgot epoch 1: the live epoch stays tracked.
    let forgot = Forgot {
        floor: 2,
        listed: vec![2],
    };
    assert_eq!(r.committer.quorum_forgotten(&forgot), 0);
    assert_eq!(r.committer.last_position(&shard(1)), Some(held));
    // The register as last read is dropped: nothing settling until read.
    assert_eq!(r.committer.quorum_settling(), None);
    r.committer.commit(&shard(2), 1, &[rec("d", 2)]).unwrap();
}
