//! A degraded epoch when only one other zone answers
//! (docs/specs/ebs-zone-loss-writes Z1, Z2; AC-2, AC-3): both peers in that
//! zone, with `degraded_zones` on; refused as before with it off or with a
//! single node there.

use std::time::{Duration, Instant};

use oss_cluster::log_ensemble::Ensembles;
use oss_format::EnsembleState;
use oss_writer::log::Position;
use oss_writer::log::quorum::{Appended, Candidate, OpenRefusal, QuorumConfig};

use super::committer::crig;
use crate::common::committer::{rec, shard, window};

use super::rig::*;

pub(super) const ROLL_AFTER: Duration = Duration::from_millis(300);

fn degraded() -> QuorumConfig {
    QuorumConfig {
        degraded_zones: true,
        ..config()
    }
}

/// Zone c lost: its candidate gone and its replica down.
pub(super) fn lose_c(r: &Rig) {
    r.fleet.lock().unwrap().candidates.retain(|c| c.zone != "c");
    r.link.set("c1", Mode::Down);
}

// docs/specs/ebs-zone-loss-writes AC-2
#[test]
fn with_one_other_zone_both_peers_are_taken_there_and_appends_land() {
    let r = rig(degraded());
    lose_c(&r);
    let epoch = r.log.open_epoch().expect("a degraded epoch opens");
    let mut peers = peers_of(&r, epoch);
    peers.sort();
    assert_eq!(peers, ["b1", "b2", "w"], "own copy and both b peers");
    assert_eq!(r.log.append(epoch, 0, 0, &frame(0)), Appended::Landed);
    let stats = r.log.stats();
    assert_eq!((stats.degraded_opens, stats.degraded), (1, true));
}

// docs/specs/ebs-zone-loss-writes AC-2
#[test]
fn with_two_other_zones_the_pick_is_unchanged() {
    let r = rig(degraded());
    let epoch = r.log.open_epoch().unwrap();
    let peers = peers_of(&r, epoch);
    assert!(peers.iter().any(|p| p.starts_with('b')), "{peers:?}");
    assert!(peers.iter().any(|p| p.starts_with('c')), "{peers:?}");
    let stats = r.log.stats();
    assert_eq!((stats.degraded_opens, stats.degraded), (0, false));
}

// docs/specs/ebs-zone-loss-writes AC-2, AC-3
#[test]
fn a_single_node_in_the_other_zone_or_the_setting_off_refuses_as_before() {
    let r = rig(degraded());
    lose_c(&r);
    r.fleet
        .lock()
        .unwrap()
        .candidates
        .retain(|c| c.node_id != "b2");
    assert_eq!(r.log.open_epoch(), Err(OpenRefusal::TooFewZones));
    let r = rig(config());
    lose_c(&r);
    assert_eq!(r.log.open_epoch(), Err(OpenRefusal::TooFewZones));
    assert_eq!(r.log.stats().degraded_opens, 0);
}

// docs/specs/ebs-zone-loss-writes AC-2 (Z2)
#[test]
fn a_peer_lost_with_its_zone_is_rolled_to_the_other_zone() {
    let r = rig(QuorumConfig {
        roll_after: ROLL_AFTER,
        ..degraded()
    });
    let first = r.log.open_epoch().unwrap();
    assert_eq!(r.log.append(first, 0, 0, &frame(0)), Appended::Landed);
    lose_c(&r);
    let until = Instant::now().checked_add(Duration::from_secs(3)).unwrap();
    let mut n = 1u64;
    let rolled = loop {
        match r.log.append(first, n, 0, &frame(n)) {
            Appended::Landed => {}
            Appended::Rolled => break true,
            other => panic!("append {n}: {other:?}"),
        }
        n += 1;
        if Instant::now() > until {
            break false;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(rolled, "rolled past the lost zone: {:?}", r.log.stats());
    let next = r.log.open_epoch().unwrap();
    let mut peers = peers_of(&r, next);
    peers.sort();
    assert_eq!(peers, ["b1", "b2", "w"]);
    let stats = r.log.stats();
    assert_eq!((stats.degraded_rolls, stats.degraded), (1, true));
    assert_eq!(r.log.append(next, 0, 0, &frame(0)), Appended::Landed);
}

/// Zone c back: its candidate live and its replica up.
pub(super) fn restore_c(r: &Rig) {
    r.fleet.lock().unwrap().candidates.push(Candidate {
        node_id: "c1".into(),
        zone: "c".into(),
    });
    r.link.set("c1", Mode::Up);
}

/// Epoch `epoch`'s state in the register.
fn state_of(r: &Rig, epoch: u64) -> EnsembleState {
    Ensembles::new(r.state.as_ref(), "t/", "w")
        .unwrap()
        .read()
        .unwrap()
        .epoch(epoch)
        .unwrap()
        .state
}

pub(super) fn returning() -> QuorumConfig {
    QuorumConfig {
        roll_after: ROLL_AFTER,
        ..degraded()
    }
}

// docs/specs/ebs-zone-loss-writes AC-4
#[test]
fn an_idle_degraded_epoch_is_ended_once_the_zone_is_back_for_roll_after() {
    let r = rig(returning());
    lose_c(&r);
    let epoch = r.log.open_epoch().unwrap();
    assert_eq!(r.log.append(epoch, 0, 0, &frame(0)), Appended::Landed);
    assert_eq!(r.log.degraded_return_due(), None, "zone c still gone");
    restore_c(&r);
    assert_eq!(
        r.log.degraded_return_due(),
        None,
        "back, not yet for roll_after"
    );
    // Gone again: the wait starts over, so 0.7 + 0.7 roll_after across
    // the flap is not yet due.
    std::thread::sleep(ROLL_AFTER.mul_f32(0.7));
    lose_c(&r);
    assert_eq!(r.log.degraded_return_due(), None);
    restore_c(&r);
    assert_eq!(r.log.degraded_return_due(), None);
    std::thread::sleep(ROLL_AFTER.mul_f32(0.7));
    assert_eq!(r.log.degraded_return_due(), None, "the wait restarted");
    std::thread::sleep(ROLL_AFTER.mul_f32(0.5));
    assert_eq!(r.log.degraded_return_due(), Some(epoch));
    assert!(r.log.end_degraded(epoch));
    assert!(!r.log.stats().degraded, "the gauge clears on the end");
    assert!(r.log.close_ended(), "closed with no append");
    assert!(
        matches!(state_of(&r, epoch), EnsembleState::Closed(_)),
        "closed before any write: {:?}",
        state_of(&r, epoch)
    );
    let next = r.log.open_epoch().unwrap();
    let peers = peers_of(&r, next);
    assert!(peers.iter().any(|p| p.starts_with('c')), "{peers:?}");
    assert_eq!(r.log.append(next, 0, 0, &frame(0)), Appended::Landed);
    let stats = r.log.stats();
    assert_eq!((stats.degraded_returns, stats.degraded), (1, false));
    assert_eq!(r.log.degraded_return_due(), None, "no longer degraded");
}

// docs/specs/ebs-zone-loss-writes AC-4
#[test]
fn a_degraded_epoch_in_use_rolls_back_after_its_next_append() {
    let r = rig(returning());
    lose_c(&r);
    let epoch = r.log.open_epoch().unwrap();
    assert_eq!(r.log.append(epoch, 0, 0, &frame(0)), Appended::Landed);
    restore_c(&r);
    r.log.request_return(epoch);
    assert_eq!(r.log.append(epoch, 1, 0, &frame(1)), Appended::Rolled);
    let stats = r.log.stats();
    assert_eq!((stats.degraded_returns, stats.rolled_held), (1, 0));
    let next = r.log.open_epoch().unwrap();
    assert!(peers_of(&r, next).iter().any(|p| p.starts_with('c')));
}

// docs/specs/ebs-zone-loss-writes AC-4
#[test]
fn a_three_zone_epoch_or_roll_after_zero_never_returns() {
    let r = rig(returning());
    let epoch = r.log.open_epoch().unwrap();
    std::thread::sleep(ROLL_AFTER.saturating_mul(2));
    assert_eq!(r.log.degraded_return_due(), None, "not degraded");
    let r = rig(degraded());
    lose_c(&r);
    let degraded_epoch = r.log.open_epoch().unwrap();
    restore_c(&r);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(
        r.log.degraded_return_due(),
        None,
        "roll_after 0 never rolls"
    );
    assert!(
        !r.log.end_degraded(degraded_epoch + 1),
        "not the epoch written"
    );
    let _ = epoch;
}

// docs/specs/ebs-zone-loss-writes AC-4 (review: no return every upkeep)
#[test]
fn a_return_that_reopens_degraded_waits_roll_after_again() {
    let r = rig(returning());
    lose_c(&r);
    let epoch = r.log.open_epoch().unwrap();
    // Zone c listed live again, but its replica does not answer.
    r.fleet.lock().unwrap().candidates.push(Candidate {
        node_id: "c1".into(),
        zone: "c".into(),
    });
    assert_eq!(r.log.degraded_return_due(), None);
    std::thread::sleep(ROLL_AFTER.mul_f32(1.2));
    assert_eq!(r.log.degraded_return_due(), Some(epoch));
    // A writer in use: the return rolls after its next append.
    r.log.request_return(epoch);
    assert_eq!(r.log.append(epoch, 0, 0, &frame(0)), Appended::Rolled);
    let next = r.log.open_epoch().unwrap();
    let mut peers = peers_of(&r, next);
    peers.sort();
    assert_eq!(peers, ["b1", "b2", "w"], "reopened degraded");
    assert_eq!(r.log.degraded_return_due(), None, "the wait starts over");
    std::thread::sleep(ROLL_AFTER.mul_f32(0.7));
    assert_eq!(r.log.degraded_return_due(), None, "not yet roll_after");
    std::thread::sleep(ROLL_AFTER.mul_f32(0.5));
    assert_eq!(r.log.degraded_return_due(), Some(next));
}

fn at(epoch: u64, ordinal: u64) -> Position {
    Position { epoch, ordinal }
}

// docs/specs/ebs-zone-loss-writes AC-4 (Z4: idle writer)
#[test]
fn the_committers_upkeep_ends_and_closes_an_idle_degraded_epoch() {
    let c = crig(returning(), window(0));
    lose_c(&c.rig);
    let first = c.committer.commit(&shard(1), 1, &[rec("a", 1)]).unwrap();
    assert_eq!(first, Some(at(1, 0)));
    restore_c(&c.rig);
    c.committer.quorum_upkeep();
    assert_eq!(state_of(&c.rig, 1), EnsembleState::Open, "not yet due");
    std::thread::sleep(ROLL_AFTER.mul_f32(1.5));
    c.committer.quorum_upkeep();
    assert!(
        matches!(state_of(&c.rig, 1), EnsembleState::Closed(_)),
        "ended and closed with no write: {:?}",
        state_of(&c.rig, 1)
    );
    let stats = c.committer.quorum_stats().unwrap();
    assert_eq!((stats.degraded_returns, stats.degraded), (1, false));
    let next = c.committer.commit(&shard(2), 1, &[rec("b", 1)]).unwrap();
    assert_eq!(next, Some(at(2, 0)), "the next window opens a new epoch");
    let peers = peers_of(&c.rig, 2);
    assert!(peers.iter().any(|p| p.starts_with('c')), "{peers:?}");
}

// docs/specs/ebs-zone-loss-writes AC-4 (Z4: writer in use)
#[test]
fn the_committers_upkeep_leaves_an_epoch_with_a_queued_window_to_roll() {
    use std::time::Duration;
    let c = crig(returning(), window(0));
    lose_c(&c.rig);
    c.committer.commit(&shard(1), 1, &[rec("a", 1)]).unwrap();
    restore_c(&c.rig);
    c.committer.quorum_upkeep();
    std::thread::sleep(ROLL_AFTER.mul_f32(1.5));
    // A window held open for a second is queued while the upkeep runs.
    c.committer.set_quorum_config(QuorumConfig {
        window: Duration::from_secs(1),
        ..returning()
    });
    std::thread::scope(|scope| {
        let queued = scope.spawn(|| c.committer.commit(&shard(2), 1, &[rec("b", 1)]));
        std::thread::sleep(Duration::from_millis(200));
        c.committer.quorum_upkeep();
        assert_eq!(state_of(&c.rig, 1), EnsembleState::Open, "not ended");
        assert_eq!(c.committer.quorum_stats().unwrap().degraded_returns, 0);
        let landed = queued.join().unwrap().unwrap();
        assert_eq!(landed, Some(at(1, 1)), "the queued window lands in 1");
    });
    assert_eq!(c.committer.quorum_stats().unwrap().degraded_returns, 1);
    c.committer.set_quorum_config(returning());
    let next = c.committer.commit(&shard(3), 1, &[rec("c", 1)]).unwrap();
    assert_eq!(next, Some(at(2, 0)), "rolled after that append");
    let peers = peers_of(&c.rig, 2);
    assert!(peers.iter().any(|p| p.starts_with('c')), "{peers:?}");
}
