//! Rolling past a failing peer (docs/specs/ebs-quorum-roll): a peer
//! behind the landed entries for `roll_after` is replaced by a new epoch
//! on a set that answered first; nothing rolls without such a set, too
//! soon, near the register's bound, or with the setting at zero.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_cluster::log_ensemble::Ensembles;
use oss_format::{EnsembleFragment, EnsembleReplica, EnsembleState};
use oss_writer::log::quorum::{Appended, Candidate, QuorumConfig};

use super::rig::*;

const ROLL_AFTER: Duration = Duration::from_millis(150);

fn rolling() -> QuorumConfig {
    QuorumConfig {
        roll_after: ROLL_AFTER,
        ..config()
    }
}

/// Appends from `n` until one answers `Rolled` (true) or `for_` passes
/// (false); every append must land. Answers the next ordinal.
fn append_until_rolled(r: &Rig, epoch: u64, n: &mut u64, for_: Duration) -> bool {
    let until = Instant::now().checked_add(for_).unwrap();
    while Instant::now() < until {
        match r.log.append(epoch, *n, 0, &frame(*n)) {
            Appended::Landed => {}
            Appended::Rolled => {
                *n = n.saturating_add(1);
                return true;
            }
            other => panic!("append {n} did not land: {other:?}"),
        }
        *n = n.saturating_add(1);
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

/// The epoch's peer in zone b and its peer in zone c.
fn b_and_c(r: &Rig, epoch: u64) -> (String, String) {
    let peers = peers_of(r, epoch);
    let b = peers.iter().find(|p| p.starts_with('b')).unwrap().clone();
    let c = peers.iter().find(|p| p.starts_with('c')).unwrap().clone();
    (b, c)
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

#[test]
fn a_peer_down_for_roll_after_rolls_to_a_live_candidate_in_its_place() {
    let r = rig(rolling());
    let first = r.log.open_epoch().unwrap();
    let (b, c) = b_and_c(&r, first);
    let slot_of_c = peers_of(&r, first).iter().position(|p| *p == c).unwrap();
    let mut n = 0;
    assert_eq!(r.log.append(first, n, 0, &frame(n)), Appended::Landed);
    n = 1;
    r.link.set(&b, Mode::Down);
    assert!(append_until_rolled(
        &r,
        first,
        &mut n,
        Duration::from_secs(3)
    ));
    let stats = r.log.stats();
    assert_eq!((stats.rolled, stats.ended), (1, 1));
    // The next open closes the rolled epoch and opens on the prepared set,
    // without waiting out a backoff.
    let next = r.log.open_epoch().unwrap();
    assert!(next > first);
    assert_eq!(state_of(&r, first), EnsembleState::Closed(Some(n - 1)));
    let peers = peers_of(&r, next);
    let other_b = if b == "b1" { "b2" } else { "b1" };
    assert!(!peers.contains(&b), "the failing peer is left out");
    assert!(peers.contains(&other_b.to_owned()));
    assert_eq!(peers[slot_of_c], c, "the remaining peer keeps its place");
    for m in 0..3 {
        assert_eq!(r.log.append(next, m, 0, &frame(m)), Appended::Landed);
    }
    // An append acks on the first peer; a lagging one catches up with
    // the next append's run.
    let mut m = 3;
    while held(&r, other_b, next, 2) != expected(2) && m < 50 {
        assert_eq!(r.log.append(next, m, 0, &frame(m)), Appended::Landed);
        m += 1;
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        held(&r, other_b, next, 2),
        expected(2),
        "three copies again"
    );
}

#[test]
fn a_hung_peer_rolls_as_a_failing_one_does() {
    let r = rig(rolling());
    let first = r.log.open_epoch().unwrap();
    let (b, _) = b_and_c(&r, first);
    assert_eq!(r.log.append(first, 0, 0, &frame(0)), Appended::Landed);
    // Answers only after a while: its slot stays busy, every append lands
    // on the other peer.
    r.link.set(&b, Mode::Slow(Duration::from_secs(2)));
    let mut n = 1;
    assert!(append_until_rolled(
        &r,
        first,
        &mut n,
        Duration::from_secs(3)
    ));
    let next = r.log.open_epoch().unwrap();
    assert!(!peers_of(&r, next).contains(&b));
    // The replacement took the hung peer's slot, whose thread still holds
    // the old call: it is not blamed for that, and nothing rolls again.
    let mut m = 0;
    assert!(!append_until_rolled(
        &r,
        next,
        &mut m,
        Duration::from_secs(1)
    ));
    assert_eq!(r.log.stats().rolled, 1);
}

#[test]
fn a_healthy_slower_peer_never_rolls() {
    let r = rig(rolling());
    let first = r.log.open_epoch().unwrap();
    let (b, _) = b_and_c(&r, first);
    // Always a little later than the other: behind at every landing, but
    // caught up by the next.
    r.link.set(&b, Mode::Slow(Duration::from_millis(5)));
    let mut n = 0;
    assert!(!append_until_rolled(
        &r,
        first,
        &mut n,
        Duration::from_millis(800)
    ));
    assert_eq!(r.log.stats().rolled, 0);
}

#[test]
fn no_roll_without_a_candidate_outside_the_remaining_peers_zone() {
    let r = rig(rolling());
    let first = r.log.open_epoch().unwrap();
    let (_, c) = b_and_c(&r, first);
    assert_eq!(r.log.append(first, 0, 0, &frame(0)), Appended::Landed);
    // Zone c has one node: without it, only zone b remains, the remaining
    // peer's.
    r.link.set(&c, Mode::Down);
    let mut n = 1;
    assert!(!append_until_rolled(
        &r,
        first,
        &mut n,
        Duration::from_millis(800)
    ));
    let stats = r.log.stats();
    assert_eq!(stats.rolled, 0);
    assert!(stats.roll_skipped_no_set >= 1);
    // Checked at most once a `roll_after`.
    assert!(stats.roll_skipped_no_set <= 6, "{stats:?}");
}

#[test]
fn no_roll_when_the_replacement_refuses_its_incarnation() {
    let r = rig(rolling());
    let first = r.log.open_epoch().unwrap();
    let (b, _) = b_and_c(&r, first);
    let other_b = if b == "b1" { "b2" } else { "b1" };
    assert_eq!(r.log.append(first, 0, 0, &frame(0)), Appended::Landed);
    r.link.set(&b, Mode::Down);
    r.link.set(other_b, Mode::Off);
    let mut n = 1;
    assert!(!append_until_rolled(
        &r,
        first,
        &mut n,
        Duration::from_millis(600)
    ));
    assert!(r.log.stats().roll_skipped_no_set >= 1);
    assert_eq!(r.log.stats().ended, 0, "nothing ended");
    // A node that refused is passed over for a while, as an open passes
    // it over, even once it answers again.
    r.link.set(other_b, Mode::Up);
    assert!(!append_until_rolled(
        &r,
        first,
        &mut n,
        Duration::from_millis(600)
    ));
    assert_eq!(r.log.stats().rolled, 0);
}

/// Rolls away from the epoch's zone-b peer, brings it back after `wait`,
/// then rolls away from its replacement. Answers the first node rolled
/// away from, the second, and the third epoch's zone-b peer. Zone b has
/// three nodes here.
fn roll_twice(wait: Duration) -> (String, String, String) {
    let r = rig(rolling());
    {
        let replica = r.link.replace("b3", r._dir.path());
        drop(replica);
        r.fleet.lock().unwrap().candidates.push(Candidate {
            node_id: "b3".into(),
            zone: "b".into(),
        });
    }
    let first = r.log.open_epoch().unwrap();
    // The open picked the best-ranked zone-b node.
    let (gone, _) = b_and_c(&r, first);
    assert_eq!(r.log.append(first, 0, 0, &frame(0)), Appended::Landed);
    r.link.set(&gone, Mode::Down);
    let mut n = 1;
    assert!(append_until_rolled(
        &r,
        first,
        &mut n,
        Duration::from_secs(3)
    ));
    let second = r.log.open_epoch().unwrap();
    let (now_b, _) = b_and_c(&r, second);
    assert_ne!(now_b, gone);
    std::thread::sleep(wait);
    r.link.set(&gone, Mode::Up);
    r.link.set(&now_b, Mode::Down);
    let mut m = 0;
    assert_eq!(r.log.append(second, m, 0, &frame(m)), Appended::Landed);
    m = 1;
    assert!(append_until_rolled(
        &r,
        second,
        &mut m,
        Duration::from_secs(3)
    ));
    let third = r.log.open_epoch().unwrap();
    let (third_b, _) = b_and_c(&r, third);
    (gone, now_b, third_b)
}

#[test]
fn a_node_rolled_away_from_is_passed_over_for_the_cooldown() {
    // Of the other two zone-b nodes, the one never rolled away from is
    // picked, though the first ranks best.
    let (gone, now_b, third_b) = roll_twice(Duration::ZERO);
    assert!(third_b != gone && third_b != now_b, "{third_b}");
}

#[test]
fn after_the_cooldown_a_node_rolled_away_from_is_picked_again() {
    // Ten times roll_after later, the best-ranked node wins again.
    let (gone, _, third_b) = roll_twice(ROLL_AFTER.saturating_mul(11));
    assert_eq!(third_b, gone);
}

#[test]
fn a_roll_after_of_zero_never_rolls() {
    let r = rig(config());
    let first = r.log.open_epoch().unwrap();
    let (b, _) = b_and_c(&r, first);
    r.link.set(&b, Mode::Down);
    let mut n = 0;
    assert!(!append_until_rolled(
        &r,
        first,
        &mut n,
        Duration::from_millis(500)
    ));
    assert_eq!(r.log.stats().rolled, 0);
}

#[test]
fn no_roll_with_the_register_near_its_bound() {
    let r = rig(rolling());
    // Epochs of an earlier process, closed with entries, fill the register
    // to the warning count before this process opens.
    let ensembles = Ensembles::new(r.state.as_ref(), "t/", "w").unwrap();
    let mut read = ensembles.read().unwrap();
    let fragment = EnsembleFragment {
        first: 0,
        replicas: vec![EnsembleReplica {
            node_id: "w".into(),
            incarnation: [7; 16],
        }],
    };
    for k in 0..47u8 {
        read = ensembles.open(&read, [k; 16], fragment.clone()).unwrap();
        let epoch = read.opened_by(&[k; 16]).unwrap().epoch;
        read = ensembles.close(&read, epoch, &[k; 16], Some(0)).unwrap();
    }
    let first = r.log.open_epoch().unwrap();
    assert_eq!(r.log.stats().epochs_held, 48);
    let (b, _) = b_and_c(&r, first);
    r.link.set(&b, Mode::Down);
    let mut n = 0;
    assert!(!append_until_rolled(
        &r,
        first,
        &mut n,
        Duration::from_millis(600)
    ));
    assert!(r.log.stats().roll_skipped_bound >= 1);
}

#[test]
fn a_committer_rolls_without_failing_a_window() {
    let r = super::committer::crig(rolling(), crate::common::committer::window(0));
    let committer = Arc::new(r.committer);
    committer
        .commit(
            &crate::common::committer::shard(1),
            1,
            &[crate::common::committer::rec("warm", 1)],
        )
        .unwrap();
    let read = Ensembles::new(r.rig.state.as_ref(), "t/", "w")
        .unwrap()
        .read()
        .unwrap();
    let first = read.ensemble.epochs.iter().map(|e| e.epoch).max().unwrap();
    let (b, _) = b_and_c(&r.rig, first);
    r.rig.link.set(&b, Mode::Down);
    let threads: Vec<_> = (1..=4u32)
        .map(|w| {
            let committer = Arc::clone(&committer);
            std::thread::spawn(move || {
                let until = Instant::now()
                    .checked_add(Duration::from_millis(1200))
                    .unwrap();
                let mut seq = 1;
                while Instant::now() < until {
                    committer
                        .commit(
                            &crate::common::committer::shard(w),
                            1,
                            &[crate::common::committer::rec(&format!("d{seq}"), seq)],
                        )
                        .expect("no window fails across a roll");
                    seq += 1;
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    let read = Ensembles::new(r.rig.state.as_ref(), "t/", "w")
        .unwrap()
        .read()
        .unwrap();
    let last = read.ensemble.epochs.iter().map(|e| e.epoch).max().unwrap();
    assert!(last > first, "rolled to a new epoch");
    assert!(!peers_of(&r.rig, last).contains(&b));
    assert!(matches!(
        read.epoch(first).unwrap().state,
        EnsembleState::Closed(Some(_))
    ));
}

#[test]
fn a_prepared_set_whose_peer_left_the_fleet_is_not_used() {
    let r = rig(rolling());
    let first = r.log.open_epoch().unwrap();
    let (b, _) = b_and_c(&r, first);
    let other_b = if b == "b1" { "b2" } else { "b1" };
    assert_eq!(r.log.append(first, 0, 0, &frame(0)), Appended::Landed);
    r.link.set(&b, Mode::Down);
    let mut n = 1;
    assert!(append_until_rolled(
        &r,
        first,
        &mut n,
        Duration::from_secs(3)
    ));
    // The replacement leaves the live candidates before the open: the open
    // chooses again, and the failing peer refuses its incarnation call.
    r.fleet
        .lock()
        .unwrap()
        .candidates
        .retain(|c| c.node_id != other_b);
    assert_eq!(
        r.log.open_epoch(),
        Err(oss_writer::log::quorum::OpenRefusal::TooFewZones)
    );
}

#[test]
fn a_prepared_set_older_than_roll_after_is_chosen_again() {
    let r = rig(rolling());
    let first = r.log.open_epoch().unwrap();
    let (b, _) = b_and_c(&r, first);
    let other_b = if b == "b1" { "b2" } else { "b1" };
    assert_eq!(r.log.append(first, 0, 0, &frame(0)), Appended::Landed);
    r.link.set(&b, Mode::Down);
    let mut n = 1;
    assert!(append_until_rolled(
        &r,
        first,
        &mut n,
        Duration::from_secs(3)
    ));
    // The replacement restarted with a new incarnation, and the open comes
    // late: it asks again rather than naming the old incarnation.
    let restarted = r.link.replace(other_b, r._dir.path());
    std::thread::sleep(ROLL_AFTER.saturating_mul(2));
    let next = r.log.open_epoch().unwrap();
    let read = Ensembles::new(r.state.as_ref(), "t/", "w")
        .unwrap()
        .read()
        .unwrap();
    let named = read.epoch(next).unwrap().fragments[0]
        .replicas
        .iter()
        .find(|p| p.node_id == other_b)
        .unwrap()
        .incarnation;
    assert_eq!(named, restarted.incarnation());
}
