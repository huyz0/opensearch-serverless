//! A node leaving closes its own epochs (docs/specs/ebs-quorum-retire): a
//! retiring log opens no epoch, ends the one being written and closes it
//! while its own copy and its peers still answer, so a later process of
//! the same node id that has lost that disk and a peer opens at once.

use std::sync::Arc;

use oss_blob::StateStore;
use oss_cluster::log_ensemble::Ensembles;
use oss_format::EnsembleState;
use oss_testkit::TempDir;
use oss_writer::log::quorum::{Appended, LogPeer, OpenRefusal, QuorumLog};

const SECOND: std::time::Duration = std::time::Duration::from_secs(1);

use super::rig::*;

fn state_of(r: &Rig, epoch: u64) -> Option<EnsembleState> {
    Ensembles::new(r.state.as_ref(), "t/", "w")
        .unwrap()
        .read()
        .unwrap()
        .epoch(epoch)
        .map(|e| e.state)
}

/// A later process of node `w` on a new disk: its own copy is a fresh
/// replica, and `w`'s old replica no longer answers.
fn on_a_new_disk(r: &Rig, dir: &TempDir) -> QuorumLog {
    let fresh = r.link.replace("w", dir.path());
    *r.own.lock().unwrap() = Some(fresh);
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

// docs/specs/ebs-quorum-retire AC-1, AC-2
#[test]
fn a_retired_log_leaves_its_epoch_closed_so_a_node_back_on_a_new_disk_writes() {
    let r = rig(config());
    let epoch = r.log.open_epoch().unwrap();
    for n in 0..3 {
        assert_eq!(r.log.append(epoch, n, 0, &frame(n)), Appended::Landed);
    }
    let peers = peers_of(&r, epoch);
    assert!(r.log.retire(Some(epoch)), "ended and closed");
    assert_eq!(state_of(&r, epoch), Some(EnsembleState::Closed(Some(2))));
    let Err(OpenRefusal::Terminal(why)) = r.log.open_epoch() else {
        panic!("a retired log opens nothing");
    };
    assert!(why.contains("retir"), "{why}");
    assert_eq!(r.log.take_closed(), [(epoch, Some(2))]);
    // Its disk is gone and one peer's too (drained and released): two of
    // the epoch's three replicas never answer again.
    let dir = TempDir::new("quorum-retire");
    // The peer in zone b, so zone b keeps a candidate for the new epoch.
    let gone = peers.iter().find(|p| p.starts_with('b')).unwrap();
    r.link.set(gone, Mode::Down);
    let again = on_a_new_disk(&r, &dir);
    let next = again.open_epoch().expect("nothing left to seal");
    assert_eq!(next, epoch + 1);
    assert_eq!(again.append(next, 0, 0, &frame(0)), Appended::Landed);
}

// docs/specs/ebs-quorum-retire AC-1 (what the retire prevents)
#[test]
fn without_the_retire_the_epoch_stays_open_and_the_node_back_on_a_new_disk_is_refused() {
    let r = rig(config());
    let epoch = r.log.open_epoch().unwrap();
    assert_eq!(r.log.append(epoch, 0, 0, &frame(0)), Appended::Landed);
    let peers = peers_of(&r, epoch);
    let dir = TempDir::new("quorum-retire");
    let gone = peers.iter().find(|p| p.starts_with('b')).unwrap();
    r.link.set(gone, Mode::Down);
    let again = on_a_new_disk(&r, &dir);
    assert!(matches!(
        again.open_epoch(),
        Err(OpenRefusal::NotClosed { epoch: 1, .. })
    ));
    assert_eq!(state_of(&r, epoch), Some(EnsembleState::Open));
}

// docs/specs/ebs-quorum-retire AC-3
#[test]
fn a_retire_while_an_append_may_be_in_flight_ends_nothing_but_opens_no_more() {
    let r = rig(config());
    let epoch = r.log.open_epoch().unwrap();
    assert_eq!(r.log.append(epoch, 0, 0, &frame(0)), Appended::Landed);
    assert!(!r.log.retire(None), "the epoch being written stays open");
    assert_eq!(state_of(&r, epoch), Some(EnsembleState::Open));
    assert!(!r.log.retire(Some(epoch + 1)), "not the epoch written");
    assert_eq!(state_of(&r, epoch), Some(EnsembleState::Open));
    // The open epoch is still written; once ended, nothing reopens.
    assert_eq!(r.log.append(epoch, 1, 0, &frame(1)), Appended::Landed);
    assert!(r.log.retire(Some(epoch)));
    assert_eq!(state_of(&r, epoch), Some(EnsembleState::Closed(Some(1))));
    assert!(matches!(r.log.open_epoch(), Err(OpenRefusal::Terminal(_))));
    let before = r.counts.total();
    assert!(r.log.retire(None), "nothing left open: idempotent");
    assert_eq!(r.counts.total(), before, "and no register request");
}

// docs/specs/ebs-quorum-retire AC-4
#[test]
fn a_retire_with_both_peers_down_leaves_the_epoch_to_the_next_process() {
    let r = rig(config());
    let epoch = r.log.open_epoch().unwrap();
    assert_eq!(r.log.append(epoch, 0, 0, &frame(0)), Appended::Landed);
    let peers = peers_of(&r, epoch);
    for peer in &peers[1..] {
        r.link.set(peer, Mode::Down);
    }
    assert!(!r.log.retire(Some(epoch)), "no seal quorum");
    assert_eq!(state_of(&r, epoch), Some(EnsembleState::Open));
    // Peers back: a later process on the same disk closes it as before.
    for peer in &peers[1..] {
        r.link.set(peer, Mode::Up);
    }
    let again = QuorumLog::new(
        "w",
        "t/",
        Arc::clone(&r.state) as Arc<dyn StateStore>,
        Box::new(FleetRef(Arc::clone(&r.fleet))),
        Arc::clone(&r.link) as Arc<dyn LogPeer>,
        Box::new(Own(Arc::clone(&r.own))),
        config(),
    );
    assert_eq!(again.open_epoch(), Ok(epoch + 1));
    assert_eq!(state_of(&r, epoch), Some(EnsembleState::Closed(Some(0))));
}

// docs/specs/ebs-quorum-retire AC-5
#[test]
fn a_retire_with_no_epoch_opened_writes_nothing() {
    let r = rig(config());
    let before = r.counts.total();
    assert!(r.log.retire(None));
    assert_eq!(r.counts.total(), before, "no register request");
    assert!(matches!(r.log.open_epoch(), Err(OpenRefusal::Terminal(_))));
}

// docs/specs/ebs-quorum-retire AC-3, through the committer
#[test]
fn a_retiring_committer_closes_its_idle_epoch_and_takes_no_more_windows() {
    let r = super::committer::crig(config(), crate::common::committer::window(0));
    let (shard, rec) = (
        crate::common::committer::shard,
        crate::common::committer::rec,
    );
    r.committer.commit(&shard(1), 1, &[rec("a", 1)]).unwrap();
    r.committer.commit(&shard(2), 1, &[rec("b", 1)]).unwrap();
    r.settle();
    assert!(r.committer.quorum_retire(SECOND));
    assert_eq!(state_of(&r.rig, 1), Some(EnsembleState::Closed(Some(1))));
    assert!(r.committer.commit(&shard(1), 1, &[rec("c", 2)]).is_err());
    assert_eq!(state_of(&r.rig, 2), None, "no epoch opened");
    assert!(r.committer.quorum_retire(SECOND), "idempotent");
    assert_eq!(r.committer.quorum_stats().unwrap().ended, 1);
}

// docs/specs/ebs-quorum-retire AC-7
#[test]
fn a_retire_past_its_deadline_ends_the_epoch_and_leaves_the_close_to_a_later_try() {
    let r = rig(config());
    let epoch = r.log.open_epoch().unwrap();
    assert_eq!(r.log.append(epoch, 0, 0, &frame(0)), Appended::Landed);
    assert!(r.log.begin_retire(Some(epoch)));
    let before = r.counts.total();
    assert!(
        !r.log.finish_retire(std::time::Duration::ZERO),
        "no time left"
    );
    assert_eq!(r.counts.total(), before, "no request with no time left");
    assert_eq!(state_of(&r, epoch), Some(EnsembleState::Open));
    assert!(r.log.finish_retire(SECOND));
    assert_eq!(state_of(&r, epoch), Some(EnsembleState::Closed(Some(0))));
}
