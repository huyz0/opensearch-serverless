//! The node's own earlier epochs (docs/specs/ebs-quorum-takeover T4, D4,
//! D5, AC-6, AC-7, AC-10): an epoch a process ended and a previous
//! process's open epoch closed by the next open; a process another of its
//! node id opened above is deposed and seals nothing.

use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

use oss_blob::{MemState, StateStore};
use oss_cluster::log_ensemble::Ensembles;
use oss_format::EnsembleState;
use oss_writer::log::quorum::{
    Appended, CloseConfig, LogPeer, OpenRefusal, QuorumConfig, QuorumLog, close_epoch,
};

use super::rig::*;

/// A second process of node `w` over the same register and replicas.
fn restarted(r: &Rig, config: QuorumConfig) -> QuorumLog {
    QuorumLog::new(
        "w",
        "t/",
        Arc::clone(&r.state) as Arc<dyn StateStore>,
        Box::new(FleetRef(Arc::clone(&r.fleet))),
        Arc::clone(&r.link) as Arc<dyn LogPeer>,
        Box::new(Own(Arc::clone(&r.own))),
        config,
    )
}

fn state_of(r: &Rig, epoch: u64) -> Option<EnsembleState> {
    let read = Ensembles::new(r.state.as_ref(), "t/", "w")
        .unwrap()
        .read()
        .unwrap();
    read.epoch(epoch).map(|e| e.state)
}

#[test]
fn a_restarted_process_closes_its_predecessors_epoch_and_the_old_one_is_deposed() {
    let r = rig(config());
    let epoch = r.log.open_epoch().unwrap();
    assert_eq!(r.log.append(epoch, 0, 0, &frame(0)), Appended::Landed);
    assert_eq!(r.log.append(epoch, 1, 0, &frame(1)), Appended::Landed);
    // Restart in place: the new process closes epoch 1 and opens 2.
    let again = restarted(&r, config());
    assert_eq!(again.open_epoch(), Ok(2));
    assert_eq!(state_of(&r, 1), Some(EnsembleState::Closed(Some(1))));
    assert_eq!(again.stats().closed, 1);
    assert!(again.take_closed().is_empty(), "not its own epoch");
    let read = Ensembles::new(r.state.as_ref(), "t/", "w")
        .unwrap()
        .read()
        .unwrap();
    let (old, new) = (read.epoch(1).unwrap().opener, read.epoch(2).unwrap().opener);
    assert!(again.wrote(&new) && !again.wrote(&old));
    assert!(r.log.wrote(&old) && !r.log.wrote(&new));
    // The old process, alive after all, is fenced, then finds epoch 2
    // above its own: deposed, it seals nothing and opens nothing.
    let Appended::Unknown { end: true, .. } = r.log.append(epoch, 2, 0, &frame(2)) else {
        panic!("the old epoch is sealed");
    };
    // The close sealed every replica of epoch 1; the seals past its quorum
    // may still be on their way, and are not the old process's.
    seals_reach(&r.link, u64::try_from(peers_of(&r, epoch).len()).unwrap());
    let seals = r.link.calls[0].load(Relaxed);
    let Err(OpenRefusal::Terminal(why)) = r.log.open_epoch() else {
        panic!("deposed");
    };
    assert!(why.contains("deposed"), "{why}");
    assert_eq!(r.link.calls[0].load(Relaxed), seals, "no seal");
    assert_eq!(state_of(&r, 2), Some(EnsembleState::Open), "untouched");
    assert!(r.log.stats().terminal);
    // The new process writes on.
    assert_eq!(again.append(2, 0, 0, &frame(0)), Appended::Landed);
}

#[test]
fn epochs_ending_unwritten_reopen_ever_more_slowly_until_one_lands() {
    let r = rig(QuorumConfig {
        open_backoff: Duration::from_millis(400),
        ..config()
    });
    let epoch = r.log.open_epoch().unwrap();
    assert_eq!(r.log.append(epoch, 0, 0, &frame(0)), Appended::Landed);
    r.log.abandon("lost track");
    assert_eq!(r.log.open_epoch(), Err(OpenRefusal::Backoff));
    std::thread::sleep(Duration::from_millis(500));
    let second = r.log.open_epoch().unwrap();
    assert_eq!(second, epoch + 1);
    assert_eq!(r.log.take_closed(), [(epoch, Some(0))]);
    // Ended again with nothing landed: the wait doubled (800 ms).
    r.log.abandon("lost track");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(r.log.open_epoch(), Err(OpenRefusal::Backoff));
    std::thread::sleep(Duration::from_millis(400));
    let third = r.log.open_epoch().unwrap();
    assert_eq!(third, second + 1);
    assert_eq!(r.log.take_closed(), [(second, None)], "closed empty");
    // A landed append clears it: the next end waits the first wait again.
    assert_eq!(r.log.append(third, 0, 0, &frame(0)), Appended::Landed);
    r.log.abandon("lost track");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(r.log.open_epoch(), Ok(third + 1));
}

#[test]
fn a_late_own_attempt_found_after_an_open_is_closed_and_deposes_nobody() {
    let r = rig(config());
    let store = Arc::new(Holding {
        inner: MemState::new(1 << 20),
        hold: std::sync::Mutex::new(false),
        held: std::sync::Mutex::new(None),
    });
    let state = Arc::clone(&store) as Arc<dyn StateStore>;
    let log = QuorumLog::new(
        "w",
        "t/",
        Arc::clone(&state),
        Box::new(FleetRef(Arc::clone(&r.fleet))),
        Arc::clone(&r.link) as Arc<dyn LogPeer>,
        Box::new(Own(Arc::clone(&r.own))),
        config(),
    );
    assert_eq!(log.open_epoch(), Ok(1));
    assert_eq!(log.append(1, 0, 0, &frame(0)), Appended::Landed);
    // A successor closes epoch 1; the writer's next append ends it.
    let ensembles = Ensembles::new(state.as_ref(), "t/", "w").unwrap();
    let link = Arc::clone(&r.link) as Arc<dyn LogPeer>;
    close_epoch(&ensembles, &link, "w", 1, CloseConfig::default()).unwrap();
    let Appended::Unknown { end: true, .. } = log.append(1, 1, 0, &frame(1)) else {
        panic!("sealed");
    };
    // The open of epoch 2 is held and lands late, unseen by the writer.
    *store.hold.lock().unwrap() = true;
    assert!(matches!(log.open_epoch(), Err(OpenRefusal::Register(_))));
    store.land();
    let mut opened = log.open_epoch();
    if matches!(opened, Err(OpenRefusal::Register(_))) {
        // The cached value was stale: the conflict brought the new one.
        opened = log.open_epoch();
    }
    assert_eq!(opened, Ok(3), "{:?}", log.stats());
    assert_eq!(
        ensembles.read().unwrap().epoch(2).map(|e| e.state),
        Some(EnsembleState::Closed(None))
    );
    assert!(!log.stats().terminal);
}

#[test]
fn a_process_opening_past_the_register_bound_still_knows_its_own_epochs() {
    let r = rig(config());
    let first = r.log.open_epoch().unwrap();
    r.log.abandon("again");
    // Epoch 2 holds an entry, so it stays in the register while the empty
    // ones after it are dropped at the bound.
    let kept = r.log.open_epoch().unwrap();
    assert_eq!(r.log.append(kept, 0, 0, &frame(0)), Appended::Landed);
    r.log.abandon("again");
    let mut last = kept;
    for _ in 0..70 {
        last = r
            .log
            .open_epoch()
            .unwrap_or_else(|e| panic!("{e} {:?}", r.log.stats()));
        r.log.abandon("again");
    }
    assert_eq!(last, first + 71);
    assert_eq!(state_of(&r, kept), Some(EnsembleState::Closed(Some(0))));
    assert!(!r.log.stats().terminal);
}

// docs/specs/ebs-quorum-roll AC-7
#[test]
fn a_deposed_log_never_rolls_however_long_its_peer_is_gone() {
    let roll_after = Duration::from_millis(150);
    let rolling = QuorumConfig {
        roll_after,
        ..config()
    };
    let r = rig(rolling);
    let epoch = r.log.open_epoch().unwrap();
    assert_eq!(r.log.append(epoch, 0, 0, &frame(0)), Appended::Landed);
    // A peer leaves the live members and stays down past roll_after: an
    // idle upkeep would roll now.
    let peer = peers_of(&r, epoch)
        .into_iter()
        .find(|p| p.starts_with('b'))
        .unwrap();
    r.fleet
        .lock()
        .unwrap()
        .candidates
        .retain(|c| c.node_id != peer);
    r.link.set(&peer, Mode::Down);
    // Restarted in place: the new process closes this epoch.
    let again = restarted(&r, rolling);
    assert_eq!(again.open_epoch(), Ok(2));
    let Appended::Unknown { end: true, .. } = r.log.append(epoch, 1, 0, &frame(1)) else {
        panic!("the old epoch is sealed");
    };
    let Err(OpenRefusal::Terminal(_)) = r.log.open_epoch() else {
        panic!("deposed");
    };
    std::thread::sleep(roll_after.saturating_mul(2));
    assert_eq!(r.log.idle_roll_ready(), None);
    assert!(!r.log.end_idle(epoch));
    r.log.request_roll(epoch);
    let Appended::Unknown { end: true, .. } = r.log.append(epoch, 1, 0, &frame(1)) else {
        panic!("a terminal log appends nothing");
    };
    let stats = r.log.stats();
    assert_eq!(
        (stats.rolled, stats.rolled_idle, stats.rolled_held),
        (0, 0, 0)
    );
    assert!(stats.terminal);
}
