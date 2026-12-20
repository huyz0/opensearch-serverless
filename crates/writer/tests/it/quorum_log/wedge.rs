//! The model's gap trace (docs/specs/ebs-quorum-wedge AC-4): a replica
//! lagging below every holder's trim is brought up to `L` by a jump, so a
//! closed epoch survives the loss of the replica that held `L` alone, and
//! a holder lost before the close reads it fails the close instead.

use std::sync::Arc;
use std::time::Duration;

use oss_blob::StateStore;
use oss_cluster::log_ensemble::Ensembles;
use oss_format::EnsembleState;
use oss_writer::log::quorum::{CloseConfig, CloseError, Closed, LogPeer, close_epoch};
use oss_writer::log::{NodeLogTakeover, Position, QuorumSource, TakeoverError};

use super::committer::{CRig, crig};
use super::rig::*;
use crate::common::committer::{rec, shard, window};

fn successor(r: &Rig) -> NodeLogTakeover {
    NodeLogTakeover::quorum(QuorumSource::new(
        "w",
        Arc::clone(&r.state) as Arc<dyn StateStore>,
        "t/",
        Arc::clone(&r.link) as Arc<dyn LogPeer>,
        CloseConfig {
            seal_timeout: Duration::from_millis(500),
        },
    ))
}

fn close(r: &Rig, epoch: u64) -> Result<Closed, CloseError> {
    let ensembles = Ensembles::new(r.state.as_ref(), "t/", "w").unwrap();
    let link = Arc::clone(&r.link) as Arc<dyn LogPeer>;
    close_epoch(
        &ensembles,
        &link,
        "w",
        epoch,
        CloseConfig {
            seal_timeout: Duration::from_millis(500),
        },
    )
}

fn ids(t: &NodeLogTakeover, n: u32) -> Result<Vec<String>, TakeoverError> {
    let mut ids = Vec::new();
    t.for_each_record(&shard(n), |r| {
        ids.push(r.id().to_owned());
        Ok::<(), TakeoverError>(())
    })?;
    Ok(ids)
}

fn state_of(r: &Rig, epoch: u64) -> EnsembleState {
    Ensembles::new(r.state.as_ref(), "t/", "w")
        .unwrap()
        .read()
        .unwrap()
        .epoch(epoch)
        .unwrap()
        .state
}

/// The trace up to the successor: entry 0 on every replica, entry 1 on
/// the writer and `b` (acked), both published, then entry 2 on the
/// writer alone with trim 2, so the writer keeps only entry 2. The writer
/// is gone after that. Answers the rig and the peers `(b, c)`.
fn traced() -> (Rig, String, String) {
    let CRig { rig, committer, .. } = crig(config(), window(0));
    let epoch = 1;
    committer.commit(&shard(1), 1, &[rec("a", 1)]).unwrap();
    let peers = peers_of(&rig, epoch);
    let (b, c) = (peers[1].clone(), peers[2].clone());
    settle(&rig, &c, epoch, 0);
    rig.link.set(&c, Mode::Down);
    committer.commit(&shard(2), 1, &[rec("b", 1)]).unwrap();
    settle(&rig, &b, epoch, 1);
    for (n, ordinal) in [(1, 0), (2, 1)] {
        committer.on_published(&shard(n), Position { epoch, ordinal });
    }
    rig.link.set(&b, Mode::Down);
    // Never acked: no peer takes it.
    assert!(committer.commit(&shard(1), 1, &[rec("c", 2)]).is_err());
    drop(committer);
    let own = held_from(&rig, "w", epoch, 2, 10);
    assert_eq!(own.iter().map(|(o, _)| *o).collect::<Vec<_>>(), [2]);
    assert!(!holds(&rig, &b, epoch, 2) && !holds(&rig, &c, epoch, 1));
    (rig, b, c)
}

/// Waits until `node` holds entry `to`: an ack's run to the slower peer
/// may answer just after it.
fn settle(r: &Rig, node: &str, epoch: u64, to: u64) {
    let until = std::time::Instant::now()
        .checked_add(Duration::from_secs(10))
        .unwrap();
    while !holds(r, node, epoch, to) {
        assert!(std::time::Instant::now() < until, "{node} never held {to}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn the_holder_of_l_lost_after_the_close_leaves_a_readable_epoch() {
    let (r, b, c) = traced();
    // The successor seals the writer's copy (`L` 2, trim 2) and `c` (1
    // behind, below the trim): `c` jumps to the trim.
    r.link.set(&b, Mode::Down);
    r.link.set(&c, Mode::Up);
    let closed = close(&r, 1).unwrap();
    assert_eq!((closed.last, closed.jumped), (Some(2), 1));
    assert_eq!(state_of(&r, 1), EnsembleState::Closed(Some(2)));
    assert!(holds(&r, &c, 1, 2));
    // The writer's volume is lost: its replica comes back empty.
    r.link.replace("w", r._dir.path());
    let t = successor(&r);
    assert_eq!(ids(&t, 1).unwrap(), ["c"], "entry 2 read from c");
    assert_eq!(ids(&t, 2).unwrap(), Vec::<String>::new(), "published");
}

#[test]
fn the_holder_of_l_lost_before_the_read_fails_the_close_and_a_fresh_one_settles_lower() {
    let (r, b, c) = traced();
    r.link.set(&b, Mode::Down);
    r.link.set(&c, Mode::Up);
    // The writer's volume is lost right after it answers its seal.
    let dir = r._dir.path().to_owned();
    let link = Arc::clone(&r.link);
    *r.link.edit_seal.lock().unwrap() = Some(Box::new(move |node, _| {
        if node == "w" {
            link.replace("w", &dir);
        }
    }));
    let err = close(&r, 1).unwrap_err();
    assert!(matches!(err, CloseError::Recovery(_)), "{err:?}");
    assert_eq!(state_of(&r, 1), EnsembleState::Open, "nothing written");
    *r.link.edit_seal.lock().unwrap() = None;
    // A fresh close counts `b` and `c` (the wiped copy is another
    // incarnation): `L` is 1.
    r.link.set(&b, Mode::Up);
    let closed = close(&r, 1).unwrap();
    assert_eq!(closed.last, Some(1));
    // No surviving replica saw the trim: the published entries are read
    // again (a replay of a published record is a no-op); entry 2, never
    // acked, is not.
    let t = successor(&r);
    assert_eq!(ids(&t, 1).unwrap(), ["a"]);
    assert_eq!(ids(&t, 2).unwrap(), ["b"]);
}

#[test]
fn l_reading_trimmed_is_taken_as_published() {
    let (r, b, c) = traced();
    r.link.set(&b, Mode::Down);
    r.link.set(&c, Mode::Up);
    assert_eq!(close(&r, 1).unwrap().last, Some(2));
    // Another closer, whose `closed` lost the register, jumped `c` past
    // `L` to a trim above it: every entry up to `L` is published.
    let replica = r.link.replica(&c);
    let frames = [&b"e3"[..]];
    let jumped = replica.recover_run(&oss_quorum_log::Run {
        writer: "w",
        epoch: 1,
        incarnation: replica.incarnation(),
        start: 0,
        first: 3,
        lac: None,
        trim: 3,
        frames: &frames,
    });
    assert_eq!(jumped.through, Some(3));
    r.link.replace("w", r._dir.path());
    let t = successor(&r);
    t.fence_all().unwrap();
    assert_eq!(ids(&t, 1).unwrap(), Vec::<String>::new());
    assert_eq!(ids(&t, 2).unwrap(), Vec::<String>::new());
}
