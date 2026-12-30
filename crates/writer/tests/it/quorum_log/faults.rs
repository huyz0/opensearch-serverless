//! Faults inside one append's window: slow and briefly failing peers, a
//! peer or own replica replaced or sealed, and catch-up runs.

use std::time::Duration;

use oss_writer::log::quorum::{Appended, QuorumConfig};

use super::rig::*;

#[test]
fn a_slow_peer_alone_still_makes_the_quorum_within_the_timeout() {
    let r = rig(config());
    let epoch = r.log.open_epoch().unwrap();
    let peers = peers_of(&r, epoch);
    r.link.set(&peers[1], Mode::Down);
    r.link
        .set(&peers[2], Mode::Slow(Duration::from_millis(150)));
    for n in 0..3 {
        assert_eq!(r.log.append(epoch, n, 0, &frame(n)), Appended::Landed);
    }
    assert_eq!(held(&r, &peers[2], epoch, 2), expected(2));
}

#[test]
fn a_peer_failure_shorter_than_the_timeout_is_retried_in_the_window() {
    // The window also waits for the writer's own sync, a real fsync here:
    // a window far longer than the failure keeps a slow disk out of it.
    let r = rig(QuorumConfig {
        ack_timeout: Duration::from_secs(5),
        ..config()
    });
    let epoch = r.log.open_epoch().unwrap();
    let peers = peers_of(&r, epoch);
    r.link.set(&peers[1], Mode::Down);
    r.link.set(&peers[2], Mode::Down);
    let link = std::sync::Arc::clone(&r.link);
    let back = peers[2].clone();
    let blip = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        link.set(&back, Mode::Up);
    });
    assert_eq!(r.log.append(epoch, 0, 0, &frame(0)), Appended::Landed);
    blip.join().unwrap();
    assert!(r.link.runs_to(&peers[2]) >= 2, "sent again after failing");
    assert_eq!(r.log.stats().unknown, 0);
}

#[test]
fn a_peer_with_another_incarnation_is_lost_to_the_fragment() {
    let r = rig(config());
    let epoch = r.log.open_epoch().unwrap();
    let peers = peers_of(&r, epoch);
    assert_eq!(r.log.append(epoch, 0, 0, &frame(0)), Appended::Landed);
    // The peer's journal was lost and started again empty.
    r.link.replace(&peers[1], r._dir.path());
    r.link.set(&peers[2], Mode::Down);
    let Appended::Unknown { end: false, .. } = r.log.append(epoch, 1, 0, &frame(1)) else {
        panic!("no quorum without the replaced peer");
    };
    assert_eq!(r.log.stats().peers_lost, 1);
    let before = r.link.runs_to(&peers[1]);
    r.link.set(&peers[2], Mode::Up);
    assert_eq!(r.log.append(epoch, 2, 0, &frame(2)), Appended::Landed);
    assert_eq!(r.link.runs_to(&peers[1]), before, "a lost peer gets no run");
    assert_eq!(held(&r, &peers[2], epoch, 2), expected(2));
}

#[test]
fn an_append_landed_before_a_late_fence_is_still_landed() {
    let r = rig(config());
    let epoch = r.log.open_epoch().unwrap();
    let peers = peers_of(&r, epoch);
    r.link.replica(&peers[2]).seal("w", epoch).unwrap();
    // The fence answers well after the first window lands, inside the
    // second.
    r.link
        .set(&peers[2], Mode::Slow(Duration::from_millis(300)));
    assert_eq!(r.log.append(epoch, 0, 0, &frame(0)), Appended::Landed);
    // It is acted on once it comes: with the other peer down, the next
    // window ends the epoch on it.
    r.link.set(&peers[1], Mode::Down);
    let Appended::Unknown { end: true, reason } = r.log.append(epoch, 1, 0, &frame(1)) else {
        panic!("the late fence ends the next window");
    };
    assert!(reason.contains("fenced"), "{reason}");
}

#[test]
fn a_refused_or_replaced_own_copy_ends_the_epoch() {
    // Sealed: the own copy refuses the entry.
    let r = rig(config());
    let epoch = r.log.open_epoch().unwrap();
    assert_eq!(r.log.append(epoch, 0, 0, &frame(0)), Appended::Landed);
    r.link.replica("w").seal("w", epoch).unwrap();
    let Appended::Unknown { end: true, reason } = r.log.append(epoch, 1, 0, &frame(1)) else {
        panic!("an own refusal ends the epoch");
    };
    assert!(reason.contains("fenced"), "{reason}");
    // An append to an epoch not open ends nothing more.
    let Appended::Unknown { end: true, .. } =
        r.log.append(epoch.saturating_add(5), 0, 0, &frame(0))
    else {
        panic!("no epoch is open");
    };
    assert_eq!(r.log.stats().ended, 1);
    // The next open closes the epoch at the last entry a seal quorum
    // holds: 0, or 1 when a peer took it before the own copy refused.
    assert_eq!(r.log.open_epoch(), Ok(epoch + 1));
    let closed = r.log.take_closed();
    assert!(
        closed == [(epoch, Some(0))] || closed == [(epoch, Some(1))],
        "{closed:?}"
    );

    // Replaced: the own replica was reopened since the epoch opened.
    let r = rig(config());
    let epoch = r.log.open_epoch().unwrap();
    assert_eq!(r.log.append(epoch, 0, 0, &frame(0)), Appended::Landed);
    let again = r.link.replace("w", r._dir.path());
    *r.own.lock().unwrap() = Some(again);
    let runs = r.link.runs.load(std::sync::atomic::Ordering::Relaxed);
    let Appended::Unknown { end: true, reason } = r.log.append(epoch, 1, 0, &frame(1)) else {
        panic!("a reopened own copy ends the epoch");
    };
    assert!(reason.contains("own"), "{reason}");
    assert_eq!(
        r.link.runs.load(std::sync::atomic::Ordering::Relaxed),
        runs,
        "nothing was sent"
    );
}

#[test]
fn a_run_past_the_lag_bound_leaves_out_the_new_entry_then_sends_it() {
    let r = rig(QuorumConfig {
        lag_entries: 2,
        ..config()
    });
    let epoch = r.log.open_epoch().unwrap();
    let peers = peers_of(&r, epoch);
    r.link.set(&peers[2], Mode::Down);
    for n in 0..5 {
        assert_eq!(r.log.append(epoch, n, 0, &frame(n)), Appended::Landed);
    }
    // Let a run still out to the down peer return before counting.
    std::thread::sleep(Duration::from_millis(100));
    r.link.set(&peers[1], Mode::Down);
    r.link.set(&peers[2], Mode::Up);
    let before = r.link.runs_to(&peers[2]);
    // The first run (0..=4) is past the bound and lacks entry 5; once it
    // returns, the window sends entry 5 on its own.
    assert_eq!(r.log.append(epoch, 5, 0, &frame(5)), Appended::Landed);
    assert_eq!(r.link.runs_to(&peers[2]), before.saturating_add(2));
    assert_eq!(held(&r, &peers[2], epoch, 5), expected(5));
}

#[test]
fn a_stalled_own_disk_bounds_the_window_and_a_busy_own_copy_sends_nothing() {
    let r = rig(config());
    let epoch = r.log.open_epoch().unwrap();
    let peers = peers_of(&r, epoch);
    r.link.set(&peers[2], Mode::Down);
    for n in 0..3 {
        assert_eq!(r.log.append(epoch, n, 0, &frame(n)), Appended::Landed);
    }
    // The lagging peer's catch-up reads the own journal while the own
    // copy's sync of the new entry stalls.
    r.link.set(&peers[2], Mode::Up);
    r.stall.store(1_500, std::sync::atomic::Ordering::SeqCst);
    let started = std::time::Instant::now();
    let Appended::Unknown { end: false, .. } = r.log.append(epoch, 3, 0, &frame(3)) else {
        panic!("the own copy did not answer in time");
    };
    assert!(
        started.elapsed() < Duration::from_millis(900),
        "the window waited {:?}",
        started.elapsed()
    );
    // The own copy is still syncing entry 3: entry 4 is not sent.
    let runs = r.link.runs.load(std::sync::atomic::Ordering::Relaxed);
    let Appended::NotSent { .. } = r.log.append(epoch, 4, 0, &frame(4)) else {
        panic!("nothing is sent behind a busy own copy");
    };
    assert_eq!(r.link.runs.load(std::sync::atomic::Ordering::Relaxed), runs);
    // Once the sync ends, the same ordinal goes out and lands.
    std::thread::sleep(Duration::from_millis(1_000));
    assert_eq!(r.log.append(epoch, 4, 0, &frame(4)), Appended::Landed);
    assert!(
        peers[1..]
            .iter()
            .any(|p| held(&r, p, epoch, 4) == expected(4)),
        "a peer holds every entry"
    );
}

#[test]
fn a_peer_behind_the_own_trim_is_lost_to_the_fragment() {
    let r = rig(config());
    let epoch = r.log.open_epoch().unwrap();
    let peers = peers_of(&r, epoch);
    r.link.set(&peers[2], Mode::Down);
    // The committer trims everything: the own copy keeps only what the
    // quorum has not confirmed.
    for n in 0..4 {
        assert_eq!(r.log.append(epoch, n, 1_000, &frame(n)), Appended::Landed);
    }
    // A run sent while it was down, still waiting for its thread, would
    // otherwise reach it once it is back.
    settle(|| r.log.stats());
    r.link.set(&peers[2], Mode::Up);
    r.link.set(&peers[1], Mode::Down);
    let Appended::Unknown { end: false, .. } = r.log.append(epoch, 4, 1_000, &frame(4)) else {
        panic!("the peer that lacks trimmed entries cannot make the quorum");
    };
    assert_eq!(r.log.stats().peers_lost, 1);
    assert!(!holds(&r, &peers[2], epoch, 0), "nothing was sent to it");
}

#[test]
fn a_closed_own_replica_is_let_go_and_its_epoch_ends() {
    let r = rig(config());
    let epoch = r.log.open_epoch().unwrap();
    assert_eq!(r.log.append(epoch, 0, 0, &frame(0)), Appended::Landed);
    // Let the runs still out to the peers return.
    std::thread::sleep(Duration::from_millis(100));
    let old = std::sync::Arc::downgrade(r.own.lock().unwrap().as_ref().unwrap());
    // The node closes its replica; the link's handle goes with a reopen.
    *r.own.lock().unwrap() = None;
    let _again = r.link.replace("w", r._dir.path());
    // A worker drops its job's handle just after the run returns.
    let until = std::time::Instant::now()
        .checked_add(Duration::from_secs(5))
        .unwrap();
    while old.upgrade().is_some() {
        assert!(
            std::time::Instant::now() < until,
            "the log keeps no handle on a closed own replica"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let Appended::Unknown { end: true, reason } = r.log.append(epoch, 1, 0, &frame(1)) else {
        panic!("a closed own copy ends the epoch");
    };
    assert!(reason.contains("closed"), "{reason}");
}

#[test]
fn a_run_out_to_a_slow_peer_is_counted_until_it_answers() {
    let r = rig(config());
    let epoch = r.log.open_epoch().unwrap();
    let peers = peers_of(&r, epoch);
    assert_eq!(r.log.append(epoch, 0, 0, &frame(0)), Appended::Landed);
    settle(|| r.log.stats());
    assert_eq!(r.log.stats().runs_out, 0, "every run answered");
    r.link.set(&peers[2], Mode::Slow(Duration::from_secs(2)));
    // The own copy and the other peer make the quorum; the slow peer's run
    // is still out when the append returns.
    assert_eq!(r.log.append(epoch, 1, 0, &frame(1)), Appended::Landed);
    assert_eq!(r.log.stats().runs_out, 1, "the slow peer's run");
    settle(|| r.log.stats());
    assert_eq!(held(&r, &peers[2], epoch, 1), expected(1));
}
