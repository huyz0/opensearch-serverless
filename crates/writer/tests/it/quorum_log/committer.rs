//! The committer on the quorum log (docs/specs/ebs-quorum-writer W1, W2):
//! windows land on a quorum, an unknown one stays pending at its slot and
//! holds the trim, an ended epoch ends the committer, and nothing reaches
//! the lease, S3 or a split.

use std::sync::Arc;

use oss_blob::{BlobStore, S3Op};
use oss_cluster::log_ensemble::Ensembles;
use oss_format::EnsembleState;
use oss_writer::log::{CommitError, CommitterConfig, NodeLogCommitter, Position};

use super::rig::*;
use crate::common::committer::{Admission, rec, shard, window};
use crate::common::emulated;

pub(super) struct CRig {
    pub(super) rig: Rig,
    pub(super) store: Arc<oss_blob::Emulator>,
    pub(super) committer: Arc<NodeLogCommitter>,
}

/// A quorum committer over the quorum rig; `rig.log` is a second log on
/// the same register and replicas, used only to read them.
pub(super) fn crig(q: oss_writer::log::quorum::QuorumConfig, c: CommitterConfig) -> CRig {
    let Rig {
        _dir,
        link,
        fleet,
        own,
        state,
        counts,
        stall,
        log,
    } = rig(q);
    let (store, node_log) = emulated();
    let committer = Arc::new(NodeLogCommitter::quorum(
        node_log,
        log,
        Box::new(Arc::new(Admission::default())),
        c,
    ));
    let reader = oss_writer::log::quorum::QuorumLog::new(
        "reader",
        "t/",
        Arc::clone(&state) as Arc<dyn oss_blob::StateStore>,
        Box::new(FleetRef(Arc::clone(&fleet))),
        Arc::clone(&link) as Arc<dyn oss_writer::log::quorum::LogPeer>,
        Box::new(Own(Arc::clone(&own))),
        q,
    );
    CRig {
        rig: Rig {
            _dir,
            link,
            fleet,
            own,
            state,
            counts,
            stall,
            log: reader,
        },
        store,
        committer,
    }
}

impl CRig {
    /// Waits until every run the committer's log sent has its answer. Done
    /// after each commit of a test's setup, no replica is busy at the next
    /// append, so none is skipped: every replica up holds every entry.
    pub(super) fn settle(&self) {
        settle(|| self.committer.quorum_stats().unwrap());
    }
}

fn at(epoch: u64, ordinal: u64) -> Position {
    Position { epoch, ordinal }
}

#[test]
fn windows_land_on_a_quorum_and_nothing_reaches_the_lease_s3_or_a_split() {
    let r = crig(config(), window(0));
    assert!(r.committer.is_quorum());
    let a = r.committer.commit(&shard(1), 1, &[rec("a", 1)]).unwrap();
    let b = r.committer.commit(&shard(2), 1, &[rec("b", 1)]).unwrap();
    assert_eq!((a, b), (Some(at(1, 0)), Some(at(1, 1))));
    let peers = peers_of(&r.rig, 1);
    assert!(peers[1..].iter().any(|p| holds(&r.rig, p, 1, 1)));
    assert!(r.committer.positions().is_empty(), "no epoch for the lease");
    r.committer.on_published(&shard(1), at(1, 0));
    r.committer.on_published(&shard(2), at(1, 1));
    assert_eq!(r.committer.trim_point(), Some(2));
    assert!(r.committer.take_complete().is_empty(), "nothing to delete");
    assert!(r.committer.pin(&shard(1), LONG, 100).is_none(), "no split");
    assert!(r.committer.held_runs(&shard(1)).is_err());
    assert_eq!(r.store.meter().count(S3Op::Put), 0, "S3 is never written");
    let stats = r.committer.quorum_stats().unwrap();
    assert_eq!((stats.landed, stats.epochs_opened), (2, 1));
}

const LONG: std::time::Duration = std::time::Duration::from_secs(60);

#[test]
fn windows_follow_the_quorum_logs_window_never_the_s3_logs() {
    use std::time::{Duration, Instant};
    // The committer is handed the S3 log's long window and PUT pacing; the
    // quorum log's own (zero, unpaced) decides.
    let s3 = CommitterConfig {
        window: LONG,
        max_window: LONG,
        put_interval: LONG,
        ..CommitterConfig::default()
    };
    let r = crig(config(), s3);
    for (i, id) in [(1, "a"), (2, "b")] {
        let began = Instant::now();
        r.committer.commit(&shard(1), 1, &[rec(id, i)]).unwrap();
        assert!(
            began.elapsed() < Duration::from_secs(10),
            "window {i} waited {:?} on the S3 window or pacing",
            began.elapsed()
        );
    }
    // A window set later applies to the next window.
    r.committer
        .set_quorum_config(oss_writer::log::quorum::QuorumConfig {
            window: Duration::from_millis(300),
            ..config()
        });
    let began = Instant::now();
    r.committer.commit(&shard(1), 1, &[rec("c", 3)]).unwrap();
    assert!(
        began.elapsed() >= Duration::from_millis(300),
        "closed after {:?}",
        began.elapsed()
    );
}

#[test]
fn an_unknown_window_stays_pending_at_its_slot_and_holds_the_trim() {
    let r = crig(config(), window(0));
    let peers = peers_of_after_first(&r);
    for p in &peers[1..] {
        r.rig.link.set(p, Mode::Down);
    }
    let failed = r.committer.commit(&shard(2), 1, &[rec("b", 1)]);
    assert!(matches!(failed, Err(CommitError::Quorum(_))), "{failed:?}");
    assert_eq!(r.committer.last_position(&shard(2)), Some(at(1, 1)));
    for p in &peers[1..] {
        r.rig.link.set(p, Mode::Up);
    }
    let c = r.committer.commit(&shard(3), 1, &[rec("c", 1)]).unwrap();
    assert_eq!(c, Some(at(1, 2)), "the next window takes the slot after it");
    r.committer.on_published(&shard(1), at(1, 0));
    r.committer.on_published(&shard(3), at(1, 2));
    assert_eq!(
        r.committer.trim_point(),
        Some(1),
        "the pending slot holds the trim"
    );
    r.committer.commit(&shard(3), 1, &[rec("d", 2)]).unwrap();
    let sealed = r.rig.link.replica("w").seal("w", 1).unwrap();
    assert!(
        sealed.trim <= 1,
        "trim {} past the pending slot",
        sealed.trim
    );
    // The pending entry went to a peer with the bytes the own copy holds.
    let own = held_from(&r.rig, "w", 1, 1, 3);
    assert_eq!(own.len(), 3);
    assert!(
        peers[1..]
            .iter()
            .any(|p| held_from(&r.rig, p, 1, 1, 3) == own)
    );
}

/// Lands one window on shard 1 and answers the epoch's peers.
fn peers_of_after_first(r: &CRig) -> Vec<String> {
    let a = r.committer.commit(&shard(1), 1, &[rec("a", 1)]).unwrap();
    assert_eq!(a, Some(at(1, 0)));
    peers_of(&r.rig, 1)
}

#[test]
fn an_ended_epoch_is_closed_and_the_next_window_lands_in_the_next_epoch() {
    let r = crig(
        oss_writer::log::quorum::QuorumConfig {
            max_unknown: 1,
            ..config()
        },
        window(0),
    );
    let peers = peers_of_after_first(&r);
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
    let later = r.committer.commit(&shard(3), 1, &[rec("c", 1)]);
    assert_eq!(later.unwrap(), Some(at(2, 0)));
    let stats = r.committer.quorum_stats().unwrap();
    assert!(!stats.terminal);
    assert_eq!((stats.epochs_opened, stats.closed), (2, 1));
    // The unknown window, on the own copy only, is in the closed epoch when
    // the own copy was in the seal quorum: then its shard stays tracked
    // there until it publishes; else it is dropped.
    let last = Ensembles::new(r.rig.state.as_ref(), "t/", "w")
        .unwrap()
        .read()
        .unwrap()
        .epoch(1)
        .unwrap()
        .state;
    let tracked = r.committer.last_position(&shard(2));
    match last {
        EnsembleState::Closed(Some(1)) => assert_eq!(tracked, Some(at(1, 1))),
        EnsembleState::Closed(Some(0)) => assert_eq!(tracked, None),
        other => panic!("epoch 1 is {other:?}"),
    }
    r.committer.on_published(&shard(1), at(1, 0));
    r.committer.on_published(&shard(2), at(1, 1));
    assert_eq!(r.committer.trim_point(), Some(0), "epoch 2 holds shard 3");
    assert!(
        r.committer.take_complete().is_empty(),
        "nothing for an S3 delete"
    );
}

#[test]
fn a_window_above_where_its_ended_epoch_closed_is_no_longer_tracked() {
    let r = crig(config(), window(0));
    peers_of_after_first(&r);
    // The own replica reopened: entry 1 is sent nowhere, the epoch ends
    // and closes at 0.
    let again = r.rig.link.replace("w", r.rig._dir.path());
    *r.rig.own.lock().unwrap() = Some(again);
    assert!(r.committer.commit(&shard(2), 1, &[rec("b", 1)]).is_err());
    assert_eq!(r.committer.last_position(&shard(2)), Some(at(1, 1)));
    assert_eq!(
        r.committer.commit(&shard(3), 1, &[rec("c", 1)]).unwrap(),
        Some(at(2, 0))
    );
    assert_eq!(r.committer.last_position(&shard(2)), None, "above L = 0");
    assert_eq!(r.committer.last_position(&shard(1)), Some(at(1, 0)));
}

#[test]
fn an_entry_past_the_replica_bound_fails_and_uses_no_slot() {
    let r = crig(
        config(),
        CommitterConfig {
            max_bytes: 64 << 20,
            ..window(0)
        },
    );
    let big = "x".repeat(oss_quorum_log::MAX_FRAME + 1);
    let doc = format!("{{\"b\":\"{big}\"}}");
    let record = oss_format::WalRecord::index("big".to_owned(), doc, 1, 1, 1);
    let failed = r.committer.commit(&shard(1), 1, &[record]);
    assert!(matches!(failed, Err(CommitError::Quorum(_))), "{failed:?}");
    assert_eq!(r.committer.last_position(&shard(1)), None);
    let a = r.committer.commit(&shard(2), 1, &[rec("a", 1)]).unwrap();
    assert_eq!(a, Some(at(1, 0)), "the slot is still free");
}

#[test]
fn a_pending_slot_published_through_still_caps_the_trim_the_replicas_get() {
    let r = crig(config(), window(0));
    let peers = peers_of_after_first(&r);
    for p in &peers[1..] {
        r.rig.link.set(p, Mode::Down);
    }
    assert!(r.committer.commit(&shard(2), 1, &[rec("b", 1)]).is_err());
    // Its shard publishes through the unknown slot: the committer's trim
    // passes it, though no quorum holds it.
    let pending = r.committer.last_position(&shard(2)).unwrap();
    assert_eq!(pending, at(1, 1));
    r.committer.on_published(&shard(1), at(1, 0));
    r.committer.on_published(&shard(2), pending);
    assert_eq!(r.committer.trim_point(), Some(2));
    // The next window, still without a quorum, sends no trim past what a
    // quorum confirmed plus one.
    assert!(r.committer.commit(&shard(3), 1, &[rec("c", 1)]).is_err());
    let sealed = r.rig.link.replica("w").seal("w", 1).unwrap();
    assert_eq!(sealed.last, Some(2));
    assert!(
        sealed.trim <= 1,
        "trim {} past the pending slot",
        sealed.trim
    );
}

#[test]
fn a_window_behind_a_busy_own_copy_fails_and_its_slot_stays_free() {
    let r = crig(config(), window(0));
    let peers = peers_of_after_first(&r);
    // The own copy's sync of the next entry stalls past two windows.
    r.rig
        .stall
        .store(1_200, std::sync::atomic::Ordering::SeqCst);
    let unknown = r.committer.commit(&shard(2), 1, &[rec("b", 1)]);
    assert!(
        matches!(unknown, Err(CommitError::Quorum(_))),
        "{unknown:?}"
    );
    let not_sent = r.committer.commit(&shard(3), 1, &[rec("c", 1)]);
    assert!(
        matches!(not_sent, Err(CommitError::Quorum(_))),
        "{not_sent:?}"
    );
    assert_eq!(r.committer.last_position(&shard(3)), None, "nothing sent");
    std::thread::sleep(std::time::Duration::from_millis(1_300));
    let c = r.committer.commit(&shard(3), 1, &[rec("c", 1)]).unwrap();
    assert_eq!(c, Some(at(1, 2)), "the free slot is taken");
    assert!(peers[1..].iter().any(|p| holds(&r.rig, p, 1, 2)));
}

struct NoWrite;

impl oss_writer::log::LeaseWrite for NoWrite {
    fn write(
        &self,
        _epochs: &[oss_format::NodeLogEpoch],
        _opens_epoch: bool,
    ) -> Result<(), oss_writer::log::Refusal> {
        panic!("a quorum committer's lease must never be written");
    }
}

#[test]
fn the_lease_keeper_refuses_a_quorum_committer() {
    let r = crig(config(), window(0));
    r.committer.commit(&shard(1), 1, &[rec("a", 1)]).unwrap();
    let (_store, node_log) = emulated();
    let keeper = oss_writer::log::LeaseKeeper::new(Box::new(NoWrite), node_log, Vec::new());
    assert!(matches!(
        keeper.renew(&r.committer),
        Err(oss_writer::log::RenewError::Lease(_))
    ));
}

#[test]
fn a_forget_untracks_epochs_the_register_no_longer_lists_and_keeps_listed_ones() {
    let r = crig(
        oss_writer::log::quorum::QuorumConfig {
            max_unknown: 1,
            ..config()
        },
        window(0),
    );
    let peers = peers_of_after_first(&r);
    for p in &peers[1..] {
        r.rig.link.set(p, Mode::Down);
    }
    assert!(r.committer.commit(&shard(2), 1, &[rec("b", 1)]).is_err());
    for p in &peers[1..] {
        r.rig.link.set(p, Mode::Up);
    }
    assert_eq!(
        r.committer.commit(&shard(3), 1, &[rec("c", 1)]).unwrap(),
        Some(at(2, 0))
    );
    // Shard 1's `a` is tracked in epoch 1, ended; epoch 2 is written.
    assert_eq!(r.committer.last_position(&shard(1)), Some(at(1, 0)));
    // This process's own closed epoch is left to its own forgets.
    assert_eq!(r.committer.quorum_settling(), None);
    let listed = oss_writer::log::Forgot {
        floor: 2,
        listed: vec![1, 2],
    };
    assert_eq!(r.committer.quorum_forgotten(&listed), 0, "still listed");
    assert_eq!(r.committer.last_position(&shard(1)), Some(at(1, 0)));
    let above = oss_writer::log::Forgot {
        floor: 0,
        listed: vec![],
    };
    assert_eq!(r.committer.quorum_forgotten(&above), 0, "above the floor");
    let gone = oss_writer::log::Forgot {
        floor: 2,
        listed: vec![2],
    };
    assert_eq!(r.committer.quorum_forgotten(&gone), 1);
    assert_eq!(r.committer.last_position(&shard(1)), None);
    assert_eq!(r.committer.last_position(&shard(3)), Some(at(2, 0)));
    // The epoch being written is never untracked, whatever a read lists.
    let none = oss_writer::log::Forgot {
        floor: 2,
        listed: vec![],
    };
    assert_eq!(r.committer.quorum_forgotten(&none), 0);
    assert_eq!(r.committer.last_position(&shard(3)), Some(at(2, 0)));
}
