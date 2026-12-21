//! An idle writer's epoch rolled past a failing peer by the committer's
//! upkeep (docs/specs/ebs-quorum-roll R-c, AC-12 to AC-15): a peer gone
//! from the live leases, or short of its mark, for `roll_after` is
//! replaced and the epoch closed with no write; nothing when no set
//! answers, before `roll_after`, with `roll_after` zero or with a window
//! queued; no request while every peer is live.

use std::time::Duration;

use oss_blob::state::StateOp;
use oss_cluster::log_ensemble::Ensembles;
use oss_format::EnsembleState;
use oss_writer::log::quorum::QuorumConfig;

use super::committer::{CRig, crig};
use super::rig::*;
use super::roll_take::replayed;
use crate::common::committer::{rec, shard, window};

const ROLL_AFTER: Duration = Duration::from_millis(200);

fn rolling() -> QuorumConfig {
    QuorumConfig {
        roll_after: ROLL_AFTER,
        ..config()
    }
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

/// Commits `n` shard 1 records, one window each, from `from`; the ids.
fn commit(c: &CRig, from: usize, n: usize) -> Vec<String> {
    (from..from.saturating_add(n))
        .map(|i| {
            let id = format!("d{i}");
            let seq = i64::try_from(i).unwrap().saturating_add(1);
            c.committer.commit(&shard(1), 1, &[rec(&id, seq)]).unwrap();
            id
        })
        .collect()
}

/// Epoch 1's peer in `zone`.
fn peer_in(c: &CRig, zone: char) -> String {
    peers_of(&c.rig, 1)
        .into_iter()
        .find(|p| p.starts_with(zone))
        .unwrap()
}

/// `node` down and gone from the live leases.
fn lose(c: &CRig, node: &str) {
    c.rig
        .fleet
        .lock()
        .unwrap()
        .candidates
        .retain(|x| x.node_id != node);
    c.rig.link.set(node, Mode::Down);
}

fn requests(c: &CRig) -> (u64, u64) {
    let counts = &c.rig.counts;
    (
        counts.count(StateOp::Read),
        counts
            .count(StateOp::Swap)
            .saturating_add(counts.count(StateOp::Create)),
    )
}

// docs/specs/ebs-quorum-roll AC-12
#[test]
fn an_idle_epoch_whose_peer_is_gone_for_roll_after_is_rolled_and_closed() {
    let c = crig(rolling(), window(0));
    let mut acked = commit(&c, 0, 3);
    let failing = peer_in(&c, 'b');
    lose(&c, &failing);
    c.committer.quorum_upkeep();
    assert_eq!(state_of(&c.rig, 1), EnsembleState::Open, "not yet due");
    std::thread::sleep(ROLL_AFTER.mul_f32(1.5));
    let before = requests(&c);
    c.committer.quorum_upkeep();
    assert!(
        matches!(state_of(&c.rig, 1), EnsembleState::Closed(_)),
        "rolled and closed with no write: {:?}",
        state_of(&c.rig, 1)
    );
    let (reads, writes) = requests(&c);
    assert_eq!(
        (
            reads.saturating_sub(before.0),
            writes.saturating_sub(before.1)
        ),
        (2, 1),
        "the close: two register reads and one write"
    );
    let stats = c.committer.quorum_stats().unwrap();
    assert_eq!((stats.rolled_idle, stats.rolled), (1, 1));
    acked.extend(commit(&c, 3, 2));
    let peers = peers_of(&c.rig, 2);
    assert!(!peers.contains(&failing), "{peers:?}");
    assert!(peers.iter().any(|p| p.starts_with('b')), "{peers:?}");
    // The writer's zone is lost too, the failing peer still down: every
    // acked record is read from the remaining peers.
    c.rig.link.set("w", Mode::Down);
    assert_eq!(replayed(&c), acked);
}

// docs/specs/ebs-quorum-roll AC-13
#[test]
fn a_peer_that_stayed_short_with_its_lease_live_rolls_the_idle_epoch() {
    let c = crig(rolling(), window(0));
    commit(&c, 0, 1);
    c.settle();
    commit(&c, 1, 1);
    // Both peers have read their runs: a peer whose run its thread has not
    // read yet is not judged short at the next append.
    c.settle();
    let failing = peer_in(&c, 'b');
    // Hung or refusing, its lease still live: the next append lands on
    // the other peer and leaves this one short of it.
    c.rig.link.set(&failing, Mode::Down);
    commit(&c, 2, 1);
    std::thread::sleep(ROLL_AFTER.mul_f32(1.5));
    c.committer.quorum_upkeep();
    assert!(matches!(state_of(&c.rig, 1), EnsembleState::Closed(_)));
    assert_eq!(c.committer.quorum_stats().unwrap().rolled_idle, 1);
    commit(&c, 3, 1);
    assert!(!peers_of(&c.rig, 2).contains(&failing));
}

// docs/specs/ebs-quorum-roll AC-14
#[test]
fn with_no_replacement_answering_the_idle_epoch_stays_and_writes_go_on() {
    let c = crig(rolling(), window(0));
    commit(&c, 0, 1);
    // Zone c's peer is gone and no other zone-c node exists.
    lose(&c, &peer_in(&c, 'c'));
    c.committer.quorum_upkeep();
    std::thread::sleep(ROLL_AFTER.mul_f32(1.5));
    c.committer.quorum_upkeep();
    c.committer.quorum_upkeep();
    assert_eq!(state_of(&c.rig, 1), EnsembleState::Open);
    let stats = c.committer.quorum_stats().unwrap();
    assert_eq!(
        (stats.roll_skipped_no_set, stats.rolled_idle),
        (1, 0),
        "counted once a roll_after"
    );
    commit(&c, 1, 1);
    assert_eq!(c.committer.quorum_stats().unwrap().rolled, 0);
    assert_eq!(state_of(&c.rig, 1), EnsembleState::Open, "landed in 1");
}

// docs/specs/ebs-quorum-roll AC-15
#[test]
fn healthy_peers_a_flapping_lease_or_roll_after_zero_roll_nothing_and_ask_nothing() {
    let c = crig(rolling(), window(0));
    commit(&c, 0, 1);
    c.settle();
    // A slow peer answers after the append lands: its watch starts, and
    // it catches up while the writer is idle. One append: a second one
    // sent while its run is still out would leave it short of that entry
    // for good, a peer the upkeep must roll past.
    let slow = peer_in(&c, 'b');
    c.rig.link.set(&slow, Mode::Slow(Duration::from_millis(50)));
    commit(&c, 1, 1);
    c.settle();
    c.rig.link.set(&slow, Mode::Up);
    let before = requests(&c);
    for _ in 0..3 {
        std::thread::sleep(ROLL_AFTER.mul_f32(0.6));
        c.committer.quorum_upkeep();
    }
    assert_eq!(requests(&c), before, "no request while every peer is live");
    // Gone, back, gone: the wait starts over each time it is seen back.
    let peer = peer_in(&c, 'b');
    let listed = c
        .rig
        .fleet
        .lock()
        .unwrap()
        .candidates
        .iter()
        .find(|x| x.node_id == peer)
        .cloned()
        .unwrap();
    // A longer roll_after here, so a stalled test thread is no roll.
    let flap = ROLL_AFTER.saturating_mul(3);
    c.committer.set_quorum_config(QuorumConfig {
        roll_after: flap,
        ..config()
    });
    lose(&c, &peer);
    c.committer.quorum_upkeep();
    std::thread::sleep(flap.mul_f32(0.6));
    c.rig.fleet.lock().unwrap().candidates.push(listed);
    c.rig.link.set(&peer, Mode::Up);
    c.committer.quorum_upkeep();
    lose(&c, &peer);
    c.committer.quorum_upkeep();
    std::thread::sleep(flap.mul_f32(0.6));
    c.committer.quorum_upkeep();
    assert_eq!(
        state_of(&c.rig, 1),
        EnsembleState::Open,
        "the wait restarted"
    );
    assert_eq!(c.committer.quorum_stats().unwrap().rolled, 0);

    let c = crig(config(), window(0));
    commit(&c, 0, 1);
    lose(&c, &peer_in(&c, 'b'));
    c.committer.quorum_upkeep();
    std::thread::sleep(ROLL_AFTER.mul_f32(1.5));
    c.committer.quorum_upkeep();
    assert_eq!(state_of(&c.rig, 1), EnsembleState::Open, "roll_after 0");
}

// docs/specs/ebs-quorum-roll AC-15
#[test]
fn a_queued_window_leaves_the_epoch_to_the_append_path() {
    let c = crig(rolling(), window(0));
    commit(&c, 0, 1);
    let failing = peer_in(&c, 'b');
    lose(&c, &failing);
    c.committer.quorum_upkeep();
    std::thread::sleep(ROLL_AFTER.mul_f32(1.5));
    c.committer.set_quorum_config(QuorumConfig {
        window: Duration::from_secs(1),
        ..rolling()
    });
    std::thread::scope(|scope| {
        let queued = scope.spawn(|| c.committer.commit(&shard(1), 1, &[rec("q", 2)]));
        std::thread::sleep(Duration::from_millis(200));
        c.committer.quorum_upkeep();
        assert_eq!(state_of(&c.rig, 1), EnsembleState::Open, "not ended");
        assert_eq!(c.committer.quorum_stats().unwrap().rolled_idle, 0);
        queued.join().unwrap().unwrap();
    });
    // The writer is in use: its appends watch the peer and roll.
    c.committer.set_quorum_config(rolling());
    let until = std::time::Instant::now()
        .checked_add(Duration::from_secs(3))
        .unwrap();
    let mut n = 2usize;
    while c.committer.quorum_stats().unwrap().rolled == 0 {
        assert!(std::time::Instant::now() < until, "no roll");
        commit(&c, n, 1);
        n = n.saturating_add(1);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(c.committer.quorum_stats().unwrap().rolled_idle, 0);
}

// docs/specs/ebs-quorum-roll AC-15 (review: no stale missing time)
#[test]
fn a_peer_gone_again_after_a_busy_spell_is_timed_afresh() {
    let roll_after = ROLL_AFTER.saturating_mul(3);
    let c = crig(
        QuorumConfig {
            roll_after,
            ..config()
        },
        window(0),
    );
    commit(&c, 0, 1);
    let peer = peer_in(&c, 'b');
    let listed = c
        .rig
        .fleet
        .lock()
        .unwrap()
        .candidates
        .iter()
        .find(|x| x.node_id == peer)
        .cloned()
        .unwrap();
    lose(&c, &peer);
    c.committer.quorum_upkeep();
    std::thread::sleep(roll_after.mul_f32(0.7));
    // Back while the writer is busy: its appends see every peer.
    c.rig.fleet.lock().unwrap().candidates.push(listed);
    c.rig.link.set(&peer, Mode::Up);
    commit(&c, 1, 2);
    lose(&c, &peer);
    c.committer.quorum_upkeep();
    std::thread::sleep(roll_after.mul_f32(0.5));
    c.committer.quorum_upkeep();
    assert_eq!(state_of(&c.rig, 1), EnsembleState::Open, "timed afresh");
    assert_eq!(c.committer.quorum_stats().unwrap().rolled, 0);
}

/// `node` out of the candidates, its lease live and still answering: a
/// draining node.
fn leave(c: &CRig, node: &str) {
    let mut fleet = c.rig.fleet.lock().unwrap();
    if let Some(at) = fleet.candidates.iter().position(|x| x.node_id == node) {
        let left = fleet.candidates.remove(at);
        fleet.leaving.push(left);
    }
}

// docs/specs/ebs-drain-quorum AC-1
#[test]
fn a_busy_epoch_rolls_off_a_peer_gone_from_the_candidates_that_still_answers() {
    let c = crig(rolling(), window(0));
    let mut acked = commit(&c, 0, 1);
    let leaving = peer_in(&c, 'b');
    leave(&c, &leaving);
    let started = std::time::Instant::now();
    let until = started.checked_add(Duration::from_secs(3)).unwrap();
    let mut n = 1usize;
    // Busy: an append lands between every upkeep, as on a loaded writer.
    while c.committer.quorum_stats().unwrap().rolled == 0 {
        assert!(std::time::Instant::now() < until, "never rolled off it");
        acked.extend(commit(&c, n, 1));
        n = n.saturating_add(1);
        c.committer.quorum_upkeep();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(started.elapsed() >= ROLL_AFTER, "not before roll_after");
    c.settle();
    // The leaving node kept answering, so it holds every entry of epoch 1
    // the other peer holds: three copies until the roll.
    let other = peers_of(&c.rig, 1)
        .into_iter()
        .find(|p| *p != leaving)
        .unwrap();
    let kept = held(&c.rig, &leaving, 1, u64::MAX);
    assert!(!kept.is_empty());
    assert_eq!(kept, held(&c.rig, &other, 1, u64::MAX));
    acked.extend(commit(&c, n, 2));
    let peers = peers_of(&c.rig, 2);
    assert!(!peers.contains(&leaving), "{peers:?}");
    // The writer's zone is lost and the left node gone: every acked
    // record is read from the remaining peers.
    c.rig.link.set(&leaving, Mode::Down);
    c.rig.link.set("w", Mode::Down);
    assert_eq!(replayed(&c), acked);
}

// docs/specs/ebs-drain-quorum AC-1
#[test]
fn a_busy_epoch_keeps_a_peer_missing_from_the_candidates_for_less_than_roll_after() {
    let roll_after = ROLL_AFTER.saturating_mul(3);
    let c = crig(
        QuorumConfig {
            roll_after,
            ..config()
        },
        window(0),
    );
    commit(&c, 0, 1);
    let peer = peer_in(&c, 'b');
    let listed = c
        .rig
        .fleet
        .lock()
        .unwrap()
        .candidates
        .iter()
        .find(|x| x.node_id == peer)
        .cloned()
        .unwrap();
    let mut n = 1usize;
    for round in 0..2 {
        leave(&c, &peer);
        let gone = std::time::Instant::now();
        while gone.elapsed() < roll_after.mul_f32(0.6) {
            commit(&c, n, 1);
            n = n.saturating_add(1);
            std::thread::sleep(Duration::from_millis(10));
        }
        // Seen back by an append, not an upkeep: the wait starts over.
        c.rig.fleet.lock().unwrap().candidates.push(listed.clone());
        commit(&c, n, 1);
        n = n.saturating_add(1);
        assert_eq!(c.committer.quorum_stats().unwrap().rolled, 0, "{round}");
    }
    assert_eq!(state_of(&c.rig, 1), EnsembleState::Open);
}

// docs/specs/ebs-drain-quorum AC-1 (review: two nodes drained at once)
#[test]
fn a_busy_epoch_whose_two_peers_both_leave_rolls_one_and_keeps_writing() {
    let c = crig(rolling(), window(0));
    let mut acked = commit(&c, 0, 1);
    let b = peer_in(&c, 'b');
    let c1 = peer_in(&c, 'c');
    leave(&c, &b);
    leave(&c, &c1);
    let until = std::time::Instant::now()
        .checked_add(Duration::from_secs(3))
        .unwrap();
    let mut n = 1usize;
    while c.committer.quorum_stats().unwrap().rolled == 0 {
        assert!(std::time::Instant::now() < until, "never rolled off them");
        acked.extend(commit(&c, n, 1));
        n = n.saturating_add(1);
        c.committer.quorum_upkeep();
        std::thread::sleep(Duration::from_millis(10));
    }
    acked.extend(commit(&c, n, 2));
    // The b peer replaced in zone b; c1, the only node of zone c, stays as
    // the remaining peer while it answers: writes go on.
    let peers = peers_of(&c.rig, 2);
    assert!(!peers.contains(&b), "{peers:?}");
    assert!(peers.contains(&c1), "{peers:?}");
    c.rig.link.set(&b, Mode::Down);
    c.rig.link.set("w", Mode::Down);
    assert_eq!(replayed(&c), acked);
}
