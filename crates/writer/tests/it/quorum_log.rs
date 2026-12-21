//! The quorum log's writer side over three real replicas in temporary
//! directories, with faults at the peers and the register
//! (docs/specs/ebs-quorum-writer AC-2 to AC-6, AC-10): appends here,
//! opens in `opens`, peer and own-copy faults within a window in
//! `faults`.

mod adopt;
mod choice;
mod close;
mod close_jump;
mod committer;
mod degraded;
mod faults;
mod force_close;
mod forget;
mod held;
mod idle_roll;
mod index;
mod measure;
mod opens;
mod own;
mod own_force_close;
mod read;
mod reap;
mod reopen;
mod retire;
mod rig;
mod roll;
mod roll_take;
mod wedge;

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use oss_cluster::log_ensemble::Ensembles;
use oss_format::EnsembleState;
use oss_quorum_log::Run;
use oss_writer::log::quorum::{Appended, OpenRefusal, QuorumConfig};

use rig::*;

#[test]
fn an_append_acks_once_the_own_copy_and_one_peer_hold_it() {
    let r = rig(config());
    let epoch = r.log.open_epoch().unwrap();
    assert_eq!(epoch, 1);
    let peers = peers_of(&r, epoch);
    assert_eq!(peers[0], "w");
    let fleet = r.fleet.lock().unwrap().candidates.clone();
    let zones: Vec<_> = peers[1..]
        .iter()
        .map(|p| fleet.iter().find(|c| &c.node_id == p).unwrap().zone.clone())
        .collect();
    let zones: Vec<&str> = zones.iter().map(String::as_str).collect();
    assert!(zones.contains(&"b") && zones.contains(&"c"), "{peers:?}");
    for n in 0..4 {
        assert_eq!(r.log.append(epoch, n, 0, &frame(n)), Appended::Landed);
    }
    assert_eq!(held(&r, "w", epoch, 3), expected(3));
    // One peer down: still acked, by the other.
    r.link.set(&peers[1], Mode::Down);
    assert_eq!(r.log.append(epoch, 4, 0, &frame(4)), Appended::Landed);
    assert_eq!(held(&r, &peers[2], epoch, 4), expected(4));
    let stats = r.log.stats();
    assert_eq!((stats.epochs_opened, stats.landed), (1, 5));
    assert!(stats.acks_one >= 1);
    assert_eq!(r.log.open_epoch().unwrap(), epoch, "the open epoch is kept");
}

#[test]
fn with_both_peers_down_an_append_is_unknown_and_is_resent_with_its_bytes() {
    let r = rig(config());
    let epoch = r.log.open_epoch().unwrap();
    let peers = peers_of(&r, epoch);
    assert_eq!(r.log.append(epoch, 0, 0, &frame(0)), Appended::Landed);
    r.link.set(&peers[1], Mode::Down);
    r.link.set(&peers[2], Mode::Down);
    let started = Instant::now();
    let Appended::Unknown { end: false, .. } = r.log.append(epoch, 1, 0, &frame(1)) else {
        panic!("unknown, epoch kept");
    };
    assert!(started.elapsed() < Duration::from_millis(500) + Duration::from_secs(1));
    assert_eq!(
        held(&r, "w", epoch, 1),
        expected(1),
        "the own copy holds it"
    );
    // The runs sent while they were down have failed: one still waiting
    // for its thread would carry entry 1 to them for the first time.
    settle(|| r.log.stats());
    // Peers back: the pending entry goes first, with the same bytes.
    r.link.set(&peers[1], Mode::Up);
    r.link.set(&peers[2], Mode::Up);
    assert_eq!(r.log.append(epoch, 2, 0, &frame(2)), Appended::Landed);
    for peer in &peers[1..] {
        // A run is out at most once a window: let any catch-up settle.
        let deadline = Instant::now() + Duration::from_secs(5);
        while held(&r, peer, epoch, 2).len() < 3 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    assert!(
        peers[1..]
            .iter()
            .any(|p| held(&r, p, epoch, 2) == expected(2)),
        "a peer holds every entry, the resent one with its first bytes"
    );
    let stats = r.log.stats();
    assert_eq!(stats.unknown, 1);
    assert!(stats.resent >= 1);
    assert!(!stats.terminal);
}

#[test]
fn too_many_unknown_appends_in_a_row_end_the_epoch_which_the_next_open_closes() {
    let r = rig(QuorumConfig {
        max_unknown: 2,
        ..config()
    });
    let epoch = r.log.open_epoch().unwrap();
    for peer in &peers_of(&r, epoch)[1..] {
        r.link.set(peer, Mode::Down);
    }
    let Appended::Unknown { end: false, .. } = r.log.append(epoch, 0, 0, &frame(0)) else {
        panic!("first unknown keeps the epoch");
    };
    let Appended::Unknown { end: true, .. } = r.log.append(epoch, 1, 0, &frame(1)) else {
        panic!("the second ends it");
    };
    // With both peers down the ended epoch cannot be sealed: the open is
    // refused and writes nothing.
    let writes = r.link.runs.load(Ordering::Relaxed);
    assert!(matches!(
        r.log.open_epoch(),
        Err(OpenRefusal::NotClosed { epoch: 1, .. })
    ));
    assert_eq!(r.link.runs.load(Ordering::Relaxed), writes);
    let stats = r.log.stats();
    assert!(!stats.terminal);
    assert_eq!(stats.ended, 1);
    let ensembles = Ensembles::new(r.state.as_ref(), "t/", "w").unwrap();
    let read = ensembles.read().unwrap();
    assert_eq!(read.ensemble.epochs.len(), 1, "no second epoch was opened");
    // Peers back: the ended epoch is closed (at the own copy's last entry
    // when it is in the seal quorum, else empty: neither entry was acked)
    // and the next opens.
    for peer in &peers_of(&r, epoch)[1..] {
        r.link.set(peer, Mode::Up);
    }
    assert_eq!(r.log.open_epoch(), Ok(2));
    let read = ensembles.read().unwrap();
    let EnsembleState::Closed(last) = read.epoch(1).unwrap().state else {
        panic!("epoch 1 closed");
    };
    assert!(matches!(last, None | Some(1)), "{last:?}");
    assert_eq!(r.log.take_closed(), [(1, last)]);
    let stats = r.log.stats();
    assert_eq!(
        (stats.closed, stats.epochs_opened, stats.epochs_held),
        (1, 2, 2)
    );
}

#[test]
fn a_fence_or_mismatch_before_a_quorum_ends_the_epoch() {
    // Fenced: the only peer up was sealed by a successor.
    let r = rig(config());
    let epoch = r.log.open_epoch().unwrap();
    let peers = peers_of(&r, epoch);
    assert_eq!(r.log.append(epoch, 0, 0, &frame(0)), Appended::Landed);
    // Every replica holds entry 0 before the faults: a run still out
    // would reach the sealed peer after its seal and be refused.
    settle(|| r.log.stats());
    r.link.set(&peers[1], Mode::Down);
    r.link.replica(&peers[2]).seal("w", epoch).unwrap();
    let Appended::Unknown { end: true, reason } = r.log.append(epoch, 1, 0, &frame(1)) else {
        panic!("a fence ends the epoch");
    };
    assert!(reason.contains("fenced"), "{reason}");
    // The fence ends the append before the own copy may have written
    // entry 1; it holds it once its run is answered.
    settle(|| r.log.stats());
    // The successor's seal and the own copy are a seal quorum: the next
    // open closes the epoch; with that peer down (and passed over for a
    // while) too few zones answer to open above it, but the log goes on.
    assert_eq!(r.log.open_epoch(), Err(OpenRefusal::TooFewZones));
    assert_eq!(r.log.take_closed(), [(epoch, Some(1))]);
    assert!(!r.log.stats().terminal);

    // Mismatch: a peer holds other bytes at the entry.
    let r = rig(config());
    let epoch = r.log.open_epoch().unwrap();
    let peers = peers_of(&r, epoch);
    r.link.set(&peers[1], Mode::Down);
    let other = r.link.replica(&peers[2]);
    let theirs: &[u8] = b"another writer's bytes";
    let incarnation = other.incarnation();
    let answer = other.append_run(&Run {
        writer: "w",
        epoch,
        incarnation,
        start: 0,
        first: 0,
        lac: None,
        trim: 0,
        frames: &[theirs],
    });
    assert_eq!(answer.through, Some(0));
    let got = r.log.append(epoch, 0, 0, &frame(0));
    let Appended::Unknown { end: true, .. } = got else {
        panic!(
            "a mismatch ends the epoch: {got:?} {:?} runs to {} {}",
            r.log.stats(),
            r.link.runs_to(&peers[1]),
            r.link.runs_to(&peers[2])
        );
    };
}

#[test]
fn a_lagging_peer_catches_up_with_runs_it_accepts() {
    let r = rig(QuorumConfig {
        lag_entries: 2,
        ..config()
    });
    let epoch = r.log.open_epoch().unwrap();
    let peers = peers_of(&r, epoch);
    r.link.set(&peers[2], Mode::Down);
    for n in 0..6 {
        assert_eq!(r.log.append(epoch, n, 0, &frame(n)), Appended::Landed);
    }
    r.link.set(&peers[2], Mode::Up);
    // Catch-up rides the appends: one run a window, none while one is out.
    let mut n = 6;
    loop {
        assert_eq!(r.log.append(epoch, n, 0, &frame(n)), Appended::Landed);
        let deadline = Instant::now() + Duration::from_secs(1);
        while held(&r, &peers[2], epoch, n).len() <= usize::try_from(n).unwrap()
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        if held(&r, &peers[2], epoch, n) == expected(n) {
            break;
        }
        n += 1;
        assert!(n < 200, "the lagging peer never caught up");
    }
    let mut n = n + 1;
    let stats = r.log.stats();
    assert_eq!(stats.peers_lost, 0, "every catch-up run was accepted");
    // It counts again once caught up: with the other peer down, it alone
    // makes the quorum. (A count of two-peer acks races the return.)
    r.link.set(&peers[1], Mode::Down);
    // Its last run may still be out: the window waits for it.
    assert_eq!(r.log.append(epoch, n, 0, &frame(n)), Appended::Landed);
    assert_eq!(held(&r, &peers[2], epoch, n), expected(n));
    n += 1;
    assert!(n > 7);
}

#[test]
fn a_frame_past_the_replica_bound_is_too_large_and_uses_no_ordinal() {
    let r = rig(config());
    let epoch = r.log.open_epoch().unwrap();
    let big = vec![0u8; oss_quorum_log::MAX_FRAME + 1];
    assert_eq!(r.log.append(epoch, 0, 0, &big), Appended::TooLarge);
    assert_eq!(r.link.runs.load(Ordering::Relaxed), 0);
    assert_eq!(r.log.append(epoch, 0, 0, &frame(0)), Appended::Landed);
}

#[test]
fn a_trim_past_what_a_quorum_holds_is_cut_to_it() {
    let r = rig(config());
    let epoch = r.log.open_epoch().unwrap();
    // A committer trim far ahead: each run carries at most its confirmed
    // entry plus one, so no replica refuses it as invalid.
    let peers = peers_of(&r, epoch);
    for n in 0..3 {
        assert_eq!(r.log.append(epoch, n, 1_000, &frame(n)), Appended::Landed);
        // Both peers take each entry before the next: a peer left behind
        // the trim could no longer be caught up, which is another loss.
        // Holding it is not enough: a peer whose answer the log has not
        // read yet is still busy, and the next append passes it over.
        settle(|| r.log.stats());
        for peer in &peers[1..] {
            assert!(holds(&r, peer, epoch, n), "{peer} never took {n}");
        }
    }
    let sealed = r.link.replica("w").seal("w", epoch).unwrap();
    assert!(
        sealed.trim <= 2,
        "trim {} past the confirmed entry plus one",
        sealed.trim
    );
    assert_eq!(r.log.stats().peers_lost, 0);
}

#[test]
fn the_confirmed_entry_sent_is_never_one_no_quorum_held() {
    let r = rig(config());
    let epoch = r.log.open_epoch().unwrap();
    assert_eq!(r.log.append(epoch, 0, 0, &frame(0)), Appended::Landed);
    for peer in &peers_of(&r, epoch)[1..] {
        r.link.set(peer, Mode::Down);
    }
    // Entries the own copy alone holds: no write quorum ever held them.
    for n in 1..3 {
        let Appended::Unknown { end: false, .. } = r.log.append(epoch, n, 0, &frame(n)) else {
            panic!("unknown");
        };
    }
    let sealed = r.link.replica("w").seal("w", epoch).unwrap();
    assert_eq!(sealed.last, Some(2));
    assert_eq!(sealed.lac, Some(0), "only entry 0 was on a write quorum");
}

// docs/specs/ebs-cost-meter AC-6
#[test]
fn an_epoch_open_costs_its_register_operations_and_an_append_none() {
    let r = rig(config());
    let epoch = r.log.open_epoch().unwrap();
    let opened = r.counts.total();
    oss_testkit::budget::check(
        "ebs.quorum_log.open_epoch.state_ops",
        opened,
        "the first epoch of a writer on the in-memory state store",
    );
    for n in 0..8 {
        assert_eq!(r.log.append(epoch, n, 0, &frame(n)), Appended::Landed);
    }
    oss_testkit::budget::check(
        "ebs.quorum_log.append.state_ops",
        r.counts.total() - opened,
        "eight appends acknowledged one at a time in an open epoch",
    );
}

// docs/specs/ebs-zone-loss-writes AC-5
#[test]
fn with_no_zone_lost_degraded_zones_and_its_return_check_cost_nothing() {
    let r = rig(degraded::returning());
    let epoch = r.log.open_epoch().unwrap();
    let opened = r.counts.total();
    for n in 0..8 {
        assert_eq!(r.log.append(epoch, n, 0, &frame(n)), Appended::Landed);
        assert_eq!(r.log.degraded_return_due(), None);
    }
    std::thread::sleep(degraded::ROLL_AFTER.saturating_mul(2));
    assert_eq!(r.log.degraded_return_due(), None);
    oss_testkit::budget::check(
        "ebs.zone_loss.no_loss.state_ops",
        r.counts.total() - opened,
        "eight appends and nine return checks in a three-zone epoch",
    );
    assert!(!r.log.stats().degraded);
}

// docs/specs/ebs-zone-loss-writes AC-5
#[test]
fn a_return_costs_the_close_of_the_degraded_epoch_and_one_open() {
    let r = rig(degraded::returning());
    degraded::lose_c(&r);
    let epoch = r.log.open_epoch().unwrap();
    assert_eq!(r.log.append(epoch, 0, 0, &frame(0)), Appended::Landed);
    degraded::restore_c(&r);
    let before = r.counts.total();
    // The first check sees the zone back and starts the wait.
    assert_eq!(r.log.degraded_return_due(), None);
    std::thread::sleep(degraded::ROLL_AFTER.mul_f32(1.2));
    assert_eq!(r.log.degraded_return_due(), Some(epoch));
    assert!(r.log.end_degraded(epoch));
    assert!(r.log.close_ended());
    let next = r.log.open_epoch().unwrap();
    assert!(peers_of(&r, next).iter().any(|p| p.starts_with('c')));
    oss_testkit::budget::check(
        "ebs.zone_loss.return.state_ops",
        r.counts.total() - before,
        "an idle degraded epoch ended, closed and the next opened on three zones",
    );
}
