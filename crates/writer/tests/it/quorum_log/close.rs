//! Closing an epoch over three real replicas, with faults at the peers
//! and the register (docs/specs/ebs-quorum-takeover AC-1 to AC-4,
//! AC-11 to AC-14, AC-16).

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use oss_blob::StateStore;
use oss_cluster::log_ensemble::Ensembles;
use oss_format::{EnsembleState, encode_log_ensemble};
use oss_writer::log::quorum::{Appended, CloseConfig, CloseError, Closed, LogPeer, close_epoch};

use super::rig::*;

/// The rig's waits, roomy enough for a loaded test machine.
fn roomy() -> oss_writer::log::quorum::QuorumConfig {
    oss_writer::log::quorum::QuorumConfig {
        ack_timeout: Duration::from_secs(5),
        ..config()
    }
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

/// The last entry the writer's own copy holds.
fn last_of(r: &Rig, epoch: u64) -> u64 {
    held(r, "w", epoch, 1_000).last().map_or(0, |(n, _)| *n)
}

fn state_of(r: &Rig, epoch: u64) -> EnsembleState {
    let read = Ensembles::new(r.state.as_ref(), "t/", "w")
        .unwrap()
        .read()
        .unwrap();
    read.epoch(epoch).unwrap().state
}

/// An epoch with entries 0 to `to` landed, and its two peers.
fn landed(r: &Rig, to: u64) -> (u64, String, String) {
    let epoch = r.log.open_epoch().unwrap();
    for n in 0..=to {
        assert_eq!(r.log.append(epoch, n, 0, &frame(n)), Appended::Landed);
        // No replica is busy at the next append, so every one holds it.
        super::rig::settle(|| r.log.stats());
    }
    let peers = peers_of(r, epoch);
    (epoch, peers[1].clone(), peers[2].clone())
}

/// Waits until `node` holds entry `to`, which an ack already proves when
/// the other peer is down: the ack's own run may answer just after. Then
/// until no run is out, so none sent to a peer that was down reaches it
/// once it is back.
fn settle(r: &Rig, node: &str, epoch: u64, to: u64) {
    let until = std::time::Instant::now()
        .checked_add(Duration::from_secs(10))
        .unwrap();
    while !holds(r, node, epoch, to) {
        assert!(std::time::Instant::now() < until, "{node} never held {to}");
        std::thread::sleep(Duration::from_millis(5));
    }
    super::rig::settle(|| r.log.stats());
}

#[test]
fn a_dead_writers_epoch_closes_at_its_last_acked_entry_and_fences_it() {
    let r = rig(roomy());
    let (epoch, b, c) = landed(&r, 4);
    r.link.set("w", Mode::Down);
    let closed = close(&r, epoch).unwrap();
    assert_eq!(closed.last, Some(4));
    // A peer whose runs were still on their way (an append acks on the
    // first peer) is filled from its own last entry, nothing else.
    assert!(closed.recovered <= 5, "{}", closed.recovered);
    assert_eq!(closed.jumped, 0);
    assert_eq!(state_of(&r, epoch), EnsembleState::Closed(Some(4)));
    for node in [&b, &c] {
        assert_eq!(held(&r, node, epoch, 9), expected(4), "{node}");
    }
    // The writer, alive after all, lands nothing more in the epoch.
    let Appended::Unknown { end: true, .. } = r.log.append(epoch, 5, 0, &frame(5)) else {
        panic!("a sealed epoch acked an append");
    };
    for node in [&b, &c] {
        assert!(!holds(&r, node, epoch, 5), "{node}");
    }
    assert_eq!(close(&r, epoch).unwrap().last, Some(4), "closed once");
}

#[test]
fn a_lagging_peer_is_filled_from_its_own_last_entry() {
    let r = rig(roomy());
    let (epoch, b, c) = landed(&r, 4);
    r.link.set(&b, Mode::Down);
    for n in 5..=7 {
        assert_eq!(r.log.append(epoch, n, 0, &frame(n)), Appended::Landed);
    }
    settle(&r, &c, epoch, last_of(&r, epoch));
    r.link.set(&b, Mode::Up);
    r.link.set("w", Mode::Down);
    let closed = close(&r, epoch).unwrap();
    assert_eq!(closed.last, Some(7));
    // The peer held 0 to 4 at most when it went down, and got nothing
    // after: what it lacked from its own last entry, and no more.
    assert!((3..=8).contains(&closed.recovered), "{}", closed.recovered);
    assert_eq!(closed.jumped, 0);
    assert_eq!(held(&r, &b, epoch, 9), expected(7));
    assert_eq!(held(&r, &c, epoch, 9), expected(7));
    assert_eq!(state_of(&r, epoch), EnsembleState::Closed(Some(7)));
}

#[test]
fn without_a_seal_quorum_nothing_is_written() {
    let r = rig(roomy());
    let (epoch, b, _) = landed(&r, 2);
    r.link.set("w", Mode::Down);
    r.link.set(&b, Mode::Down);
    let err = close(&r, epoch).unwrap_err();
    assert!(
        matches!(err, CloseError::NoSealQuorum { answered: 1 }),
        "{err:?}"
    );
    assert_eq!(state_of(&r, epoch), EnsembleState::Open);
}

#[test]
fn losing_the_replica_holding_l_after_the_seal_fails_the_close() {
    let r = rig(roomy());
    let (epoch, b, c) = landed(&r, 4);
    r.link.set(&b, Mode::Down);
    for n in 5..=7 {
        assert_eq!(r.log.append(epoch, n, 0, &frame(n)), Appended::Landed);
    }
    settle(&r, &c, epoch, last_of(&r, epoch));
    r.link.set(&b, Mode::Up);
    r.link.set("w", Mode::Down);
    r.link.failing_reads.lock().unwrap().insert(c.clone());
    let err = close(&r, epoch).unwrap_err();
    assert!(matches!(err, CloseError::Recovery(_)), "{err:?}");
    assert_eq!(state_of(&r, epoch), EnsembleState::Open, "L never lowered");
    r.link.failing_reads.lock().unwrap().clear();
    assert_eq!(close(&r, epoch).unwrap().last, Some(7));
}

#[test]
fn a_successor_dying_mid_recovery_leaves_the_epoch_for_the_next() {
    let r = rig(roomy());
    let (epoch, b, c) = landed(&r, 4);
    r.link.set(&b, Mode::Down);
    for n in 5..=7 {
        assert_eq!(r.log.append(epoch, n, 0, &frame(n)), Appended::Landed);
    }
    settle(&r, &c, epoch, last_of(&r, epoch));
    r.link.set(&b, Mode::Up);
    r.link.set("w", Mode::Down);
    r.link.failing_recovers.lock().unwrap().insert(b.clone());
    assert!(matches!(close(&r, epoch), Err(CloseError::Recovery(_))));
    assert_eq!(state_of(&r, epoch), EnsembleState::Open);
    r.link.failing_recovers.lock().unwrap().clear();
    let closed = close(&r, epoch).unwrap();
    assert_eq!(closed.last, Some(7), "no lower than any acked entry");
    assert_eq!(held(&r, &b, epoch, 9), expected(7));
}

#[test]
fn a_seal_answer_from_another_incarnation_is_not_counted() {
    let r = rig(roomy());
    let (epoch, b, c) = landed(&r, 3);
    r.link.replace(&c, r._dir.path());
    r.link.set("w", Mode::Down);
    let err = close(&r, epoch).unwrap_err();
    assert!(
        matches!(err, CloseError::NoSealQuorum { answered: 1 }),
        "{err:?}"
    );
    r.link.set("w", Mode::Up);
    // The stranger answers before the quorum forms, so its answer is seen.
    r.link.set(&b, Mode::Slow(Duration::from_millis(300)));
    let closed = close(&r, epoch).unwrap();
    assert_eq!(closed.wrong_incarnation, 1);
    assert_eq!(closed.last, Some(3));
    assert_eq!(held(&r, &b, epoch, 9), expected(3));
    assert!(
        held(&r, &c, epoch, 9).is_empty(),
        "the stranger is not filled"
    );
}

#[test]
fn two_successors_at_once_close_at_one_l_with_identical_bytes() {
    let r = rig(roomy());
    let (epoch, b, c) = landed(&r, 4);
    r.link.set(&b, Mode::Down);
    for n in 5..=9 {
        assert_eq!(r.log.append(epoch, n, 0, &frame(n)), Appended::Landed);
    }
    settle(&r, &c, epoch, last_of(&r, epoch));
    r.link.set(&b, Mode::Up);
    r.link.set("w", Mode::Down);
    let (one, two) = std::thread::scope(|s| {
        let one = s.spawn(|| close(&r, epoch));
        let two = s.spawn(|| close(&r, epoch));
        (one.join().unwrap(), two.join().unwrap())
    });
    let (one, two) = (one.unwrap(), two.unwrap());
    assert_eq!((one.last, two.last), (Some(9), Some(9)));
    assert_eq!(state_of(&r, epoch), EnsembleState::Closed(Some(9)));
    assert_eq!(held(&r, &b, epoch, 20), expected(9));
    assert_eq!(held(&r, &c, epoch, 20), expected(9));
}

#[test]
fn an_empty_epoch_closes_holding_nothing() {
    let r = rig(roomy());
    let epoch = r.log.open_epoch().unwrap();
    r.link.set("w", Mode::Down);
    let closed = close(&r, epoch).unwrap();
    assert_eq!(
        closed,
        Closed {
            answered: 2,
            ..Closed::default()
        },
        "two peers answered; nothing held, recovered or forced"
    );
    assert_eq!(state_of(&r, epoch), EnsembleState::Closed(None));
}

#[test]
fn a_register_moved_by_a_live_predecessor_is_closed_on_its_new_generation() {
    let r = rig(roomy());
    let (epoch, _, _) = landed(&r, 2);
    r.link.set("w", Mode::Down);
    // While the seals go out, the register moves for another reason: the
    // predecessor, still alive, raises its floor with a new epoch. The rig
    // holds the hook's lock while it runs, so the move lands before any
    // seal answers.
    let state = Arc::clone(&r.state);
    let once = std::sync::atomic::AtomicBool::new(false);
    *r.link.on_seal.lock().unwrap() = Some(Box::new(move |_| {
        if !once.swap(true, Ordering::SeqCst) {
            let ensembles = Ensembles::new(state.as_ref(), "t/", "w").unwrap();
            let read = ensembles.read().unwrap();
            let fragment = read.epoch(epoch).unwrap().fragments[0].clone();
            ensembles.open(&read, [7; 16], fragment).unwrap();
        }
    }));
    let closed = close(&r, epoch).unwrap();
    assert_eq!(closed.last, Some(2));
    assert_eq!(state_of(&r, epoch), EnsembleState::Closed(Some(2)));
    assert_eq!(
        state_of(&r, epoch.saturating_add(1)),
        EnsembleState::Open,
        "the other epoch kept"
    );
}

#[test]
fn an_epoch_of_two_fragments_is_not_closed() {
    let r = rig(roomy());
    let (epoch, _, _) = landed(&r, 1);
    let ensembles = Ensembles::new(r.state.as_ref(), "t/", "w").unwrap();
    let read = ensembles.read().unwrap();
    let mut two = read.ensemble.clone();
    let mut second = two.epochs[0].fragments[0].clone();
    second.first = 2;
    two.epochs[0].fragments.push(second);
    let value = encode_log_ensemble(&two).unwrap();
    let key = oss_format::log_ensemble_key("t/", "w").unwrap();
    r.state
        .swap(&key, read.generation, value.as_bytes())
        .unwrap();
    let seals = r.link.calls[0].load(Ordering::Relaxed);
    assert!(matches!(close(&r, epoch), Err(CloseError::Fragments(2))));
    assert_eq!(
        r.link.calls[0].load(Ordering::Relaxed),
        seals,
        "nothing sealed"
    );
    assert_eq!(state_of(&r, epoch), EnsembleState::Open);
}

#[test]
fn a_close_reads_and_recovers_in_few_calls() {
    let r = rig(roomy());
    let (epoch, b, c) = landed(&r, 4);
    r.link.set(&b, Mode::Down);
    for n in 5..=40 {
        assert_eq!(r.log.append(epoch, n, 0, &frame(n)), Appended::Landed);
    }
    settle(&r, &c, epoch, last_of(&r, epoch));
    r.link.set(&b, Mode::Up);
    r.link.set("w", Mode::Down);
    let before: Vec<u64> = r
        .link
        .calls
        .iter()
        .map(|c| c.load(Ordering::Relaxed))
        .collect();
    let closed = close(&r, epoch).unwrap();
    assert_eq!(closed.last, Some(40));
    assert!(closed.recovered >= 36, "{}", closed.recovered);
    let made: Vec<u64> = r
        .link
        .calls
        .iter()
        .zip(&before)
        .map(|(c, b)| c.load(Ordering::Relaxed).saturating_sub(*b))
        .collect();
    // The seal to the dead writer may still be on its thread.
    assert!((2..=3).contains(&made[0]), "{made:?}");
    assert_eq!(made[1..], [1, 1], "one read, one recovered run");
}

#[test]
fn a_peer_lacking_entries_below_every_holders_trim_jumps_to_that_trim() {
    let r = rig(roomy());
    let (epoch, b, c) = landed(&r, 4);
    settle(&r, &b, epoch, 0);
    r.link.set(&b, Mode::Down);
    // The other peer acks 5 untrimmed (so holds 0 to 5), then 6 and 7
    // trim below 6: a peer behind the trim would be lost to the fragment.
    for n in 5..=7 {
        let trim = if n == 5 { 0 } else { 6 };
        assert_eq!(r.log.append(epoch, n, trim, &frame(n)), Appended::Landed);
    }
    settle(&r, &c, epoch, 7);
    r.link.set(&b, Mode::Up);
    r.link.set("w", Mode::Down);
    let closed = close(&r, epoch).unwrap();
    assert_eq!(closed.last, Some(7));
    assert_eq!((closed.jumped, closed.recovered), (1, 2));
    assert!(holds(&r, &b, epoch, 7), "filled from the holder's trim");
    assert_eq!(state_of(&r, epoch), EnsembleState::Closed(Some(7)));
}

#[test]
fn an_entry_above_the_confirmed_one_that_no_answer_holds_fails_the_close() {
    let r = rig(roomy());
    let (epoch, b, c) = landed(&r, 4);
    r.link.set(&b, Mode::Down);
    for n in 5..=7 {
        assert_eq!(r.log.append(epoch, n, 0, &frame(n)), Appended::Landed);
    }
    settle(&r, &c, epoch, 7);
    r.link.set(&b, Mode::Up);
    r.link.set("w", Mode::Down);
    // The only holder of 7 answers as if it held nothing below 6, and no
    // entry past 4 confirmed: 5 is above the confirmed entry and held by
    // no answered run.
    let holder = c.clone();
    let lagging = r.link.replica(&b);
    *r.link.edit_seal.lock().unwrap() = Some(Box::new(move |node, sealed| {
        if node == holder {
            sealed.start = Some(6);
        }
        // Confirmed no further than the lagging peer holds (sealed by now,
        // so it holds no more).
        let held = lagging.seal("w", epoch).unwrap().last;
        sealed.lac = sealed.lac.min(held);
    }));
    let err = close(&r, epoch).unwrap_err();
    assert!(matches!(err, CloseError::Recovery(_)), "{err:?}");
    assert_eq!(state_of(&r, epoch), EnsembleState::Open);
}

#[test]
fn a_close_losing_to_another_l_takes_the_registers() {
    let r = rig(oss_writer::log::quorum::QuorumConfig {
        ack_timeout: Duration::from_secs(1),
        ..roomy()
    });
    let (epoch, b, c) = landed(&r, 4);
    // Let the runs still out to the peers return.
    std::thread::sleep(Duration::from_millis(100));
    // Entry 5 reaches the writer's own copy only.
    r.link.set(&b, Mode::Down);
    r.link.set(&c, Mode::Down);
    let Appended::Unknown { .. } = r.log.append(epoch, 5, 0, &frame(5)) else {
        panic!("no peer took entry 5");
    };
    assert_eq!(last_of(&r, epoch), 5);
    // This close seals the own copy and b, so its `L` is 5; meanwhile
    // another successor, which sealed b and c, closes the epoch at 4 (its
    // seals are simulated: the register is written from the seal hook).
    r.link.set(&b, Mode::Up);
    let state = Arc::clone(&r.state);
    let once = std::sync::atomic::AtomicBool::new(false);
    *r.link.on_seal.lock().unwrap() = Some(Box::new(move |_| {
        if !once.swap(true, Ordering::SeqCst) {
            let ensembles = Ensembles::new(state.as_ref(), "t/", "w").unwrap();
            let read = ensembles.read().unwrap();
            let opener = read.epoch(epoch).unwrap().opener;
            ensembles.close(&read, epoch, &opener, Some(4)).unwrap();
        }
    }));
    let closed = close(&r, epoch).unwrap();
    assert_eq!(closed.last, Some(4), "the register's L, not its own");
    assert_eq!(state_of(&r, epoch), EnsembleState::Closed(Some(4)));
}
