//! A shard of this process readied to reopen from its own log
//! (docs/specs/ebs-own-reopen AC-4): the epoch being written that holds
//! its entries is ended as a roll and closed, with no open backoff, so
//! another shard writes on at once; never while a window is queued; never
//! at the roll bound; a shard holding nothing is clean, asking nothing.
//! The close is decided by the seal quorum (AC-3): an entry only the own
//! copy held is cut when the two peers seal it, an unknown entry a peer
//! holds is kept, as a successor on another node replays them; a
//! successor closing at the same time agrees with the reopen (AC-5).

use std::time::Duration;

use oss_blob::state::StateOp;
use oss_cluster::log_ensemble::Ensembles;
use oss_format::EnsembleState;
use oss_writer::log::OwnReopen;
use oss_writer::log::quorum::QuorumConfig;

use super::committer::{CRig, crig};
use super::rig::*;
use super::roll_take::replayed;
use crate::common::committer::{rec, shard, window};

/// A long open backoff: an epoch ended as a failure would hold the next
/// open back this long.
fn backing_off() -> QuorumConfig {
    QuorumConfig {
        open_backoff: Duration::from_secs(30),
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

fn commit(c: &CRig, on: u32, id: &str, seq: i64) {
    c.committer.commit(&shard(on), 1, &[rec(id, seq)]).unwrap();
}

/// Register reads, swaps and creates since `before` (from [`counts`]).
fn counts_since(c: &CRig, before: (u64, u64, u64)) -> (u64, u64, u64) {
    let now = counts(c);
    (
        now.0.saturating_sub(before.0),
        now.1.saturating_sub(before.1),
        now.2.saturating_sub(before.2),
    )
}

fn counts(c: &CRig) -> (u64, u64, u64) {
    let counts = &c.rig.counts;
    (
        counts.count(StateOp::Read),
        counts.count(StateOp::Swap),
        counts.count(StateOp::Create),
    )
}

fn requests(c: &CRig) -> u64 {
    let counts = &c.rig.counts;
    counts
        .count(StateOp::Read)
        .saturating_add(counts.count(StateOp::Swap))
        .saturating_add(counts.count(StateOp::Create))
}

#[test]
fn the_epoch_holding_the_shard_is_rolled_and_closed_and_others_write_on() {
    let c = crig(backing_off(), window(0));
    commit(&c, 1, "a", 1);
    commit(&c, 2, "x", 1);
    commit(&c, 1, "b", 2);
    let before = requests(&c);
    assert_eq!(c.committer.reopen_own(&shard(3)), OwnReopen::Clean);
    assert_eq!(requests(&c), before, "nothing held: no request");
    let before = counts(&c);
    assert_eq!(c.committer.reopen_own(&shard(1)), OwnReopen::Ready);
    assert_eq!(
        counts_since(&c, before),
        (2, 1, 0),
        "the close: two register reads and one swap"
    );
    assert!(
        matches!(state_of(&c.rig, 1), EnsembleState::Closed(_)),
        "{:?}",
        state_of(&c.rig, 1)
    );
    let stats = c.committer.quorum_stats().unwrap();
    assert_eq!((stats.rolled_reopen, stats.rolled), (1, 1));
    assert!(
        c.committer.last_position(&shard(1)).is_some(),
        "its acknowledged entries stay tracked for the replay"
    );
    let before = requests(&c);
    assert_eq!(c.committer.reopen_own(&shard(1)), OwnReopen::Ready);
    assert_eq!(requests(&c), before, "already closed: no request");
    // No backoff: the other shard writes on in the next epoch at once.
    commit(&c, 2, "y", 2);
    assert_eq!(state_of(&c.rig, 2), EnsembleState::Open);
    assert_eq!(
        replayed(&c),
        ["a", "b"],
        "shard 1 read from the closed epoch"
    );
}

#[test]
fn a_queued_window_rolls_the_epoch_after_it_lands_and_the_next_try_is_ready() {
    let c = crig(config(), window(0));
    commit(&c, 1, "a", 1);
    c.committer.set_quorum_config(QuorumConfig {
        window: Duration::from_secs(1),
        ..config()
    });
    std::thread::scope(|scope| {
        let queued = scope.spawn(|| c.committer.commit(&shard(2), 1, &[rec("q", 1)]));
        std::thread::sleep(Duration::from_millis(200));
        let before = requests(&c);
        assert_eq!(c.committer.reopen_own(&shard(1)), OwnReopen::Busy);
        assert_eq!(requests(&c), before, "busy: no request");
        assert_eq!(state_of(&c.rig, 1), EnsembleState::Open, "not ended");
        queued.join().unwrap().unwrap();
    });
    c.committer.set_quorum_config(config());
    assert_eq!(
        c.committer.quorum_stats().unwrap().rolled_reopen,
        1,
        "rolled after q landed"
    );
    assert_eq!(c.committer.reopen_own(&shard(1)), OwnReopen::Ready);
    assert!(matches!(state_of(&c.rig, 1), EnsembleState::Closed(_)));
}

#[test]
fn a_node_writing_other_shards_without_pause_reopens_within_a_few_tries() {
    let c = crig(config(), window(0));
    commit(&c, 1, "a", 1);
    let stop = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut seq = 1i64;
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                commit(&c, 2, &format!("x{seq}"), seq);
                seq = seq.saturating_add(1);
            }
        });
        std::thread::sleep(Duration::from_millis(50));
        let mut tries = 0u32;
        let ready = loop {
            tries = tries.saturating_add(1);
            match c.committer.reopen_own(&shard(1)) {
                OwnReopen::Ready => break true,
                _ if tries >= 50 => break false,
                _ => std::thread::sleep(Duration::from_millis(20)),
            }
        };
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(ready, "not ready after {tries} tries");
    });
    assert_eq!(replayed(&c), ["a"]);
}

#[test]
fn a_failed_close_is_not_tried_again_before_a_wait() {
    let c = crig(config(), window(0));
    commit(&c, 1, "a", 1);
    let peers = peers_of(&c.rig, 1);
    for peer in &peers {
        c.rig.link.set(peer, Mode::Down);
    }
    assert_eq!(
        c.committer.reopen_own(&shard(1)),
        OwnReopen::Busy,
        "no seal quorum"
    );
    let before = requests(&c);
    assert_eq!(c.committer.reopen_own(&shard(1)), OwnReopen::Busy);
    assert_eq!(requests(&c), before, "within the wait: no request");
    for peer in &peers {
        c.rig.link.set(peer, Mode::Up);
    }
    std::thread::sleep(Duration::from_millis(1100));
    assert_eq!(c.committer.reopen_own(&shard(1)), OwnReopen::Ready);
    assert_eq!(replayed(&c), ["a"]);
}

#[test]
fn at_the_roll_bound_the_reopen_is_busy_and_nothing_ends() {
    let c = crig(config(), window(0));
    let mut readied = 0u64;
    for i in 0..60i64 {
        commit(&c, 1, &format!("d{i}"), i.saturating_add(1));
        match c.committer.reopen_own(&shard(1)) {
            OwnReopen::Ready => readied = readied.saturating_add(1),
            OwnReopen::Busy => break,
            OwnReopen::Clean => panic!("its entries are tracked"),
        }
    }
    let stats = c.committer.quorum_stats().unwrap();
    // The register holds the first epoch and each readied one: the 48th
    // would reach the bound.
    assert_eq!(readied, 47);
    assert_eq!(stats.rolled_reopen, readied);
    assert!(stats.roll_skipped_bound >= 1, "{stats:?}");
    let last = readied.saturating_add(1);
    assert_eq!(state_of(&c.rig, last), EnsembleState::Open, "still written");
}

// docs/specs/ebs-own-reopen AC-3
#[test]
fn an_entry_only_the_own_copy_held_is_cut_by_a_close_from_the_two_peers() {
    let c = crig(backing_off(), window(0));
    commit(&c, 1, "a", 1);
    let peers = peers_of(&c.rig, 1);
    for p in &peers[1..] {
        c.rig.link.set(p, Mode::Down);
    }
    let failed = c.committer.commit(&shard(1), 1, &[rec("b", 2)]);
    assert!(failed.is_err(), "{failed:?}");
    assert_eq!(
        held_from(&c.rig, "w", 1, 1, 2).len(),
        1,
        "b on the own copy only"
    );
    // The own copy answers nobody while the peers answer again: the close
    // seals from the two peers alone.
    let own = c.rig.own.lock().unwrap().take();
    c.rig.link.set("w", Mode::Down);
    for p in &peers[1..] {
        c.rig.link.set(p, Mode::Up);
    }
    assert_eq!(c.committer.reopen_own(&shard(1)), OwnReopen::Ready);
    assert!(
        matches!(state_of(&c.rig, 1), EnsembleState::Closed(_)),
        "{:?}",
        state_of(&c.rig, 1)
    );
    *c.rig.own.lock().unwrap() = own;
    c.rig.link.set("w", Mode::Up);
    assert_eq!(
        held_from(&c.rig, "w", 1, 1, 2).len(),
        1,
        "the own copy still holds b past the close"
    );
    assert_eq!(replayed(&c), ["a"], "b is cut, a is kept");
}

// docs/specs/ebs-own-reopen AC-3
#[test]
fn an_unknown_entry_that_reached_a_peer_is_kept_by_the_reopen() {
    let c = crig(backing_off(), window(0));
    commit(&c, 1, "a", 1);
    let peers = peers_of(&c.rig, 1);
    // The own copy's sync of the next entry stalls past the window and
    // one peer is down: the entry reaches one peer only and its outcome is
    // unknown.
    c.rig.link.set(&peers[2], Mode::Down);
    c.rig
        .stall
        .store(1_200, std::sync::atomic::Ordering::SeqCst);
    let unknown = c.committer.commit(&shard(1), 1, &[rec("b", 2)]);
    assert!(unknown.is_err(), "{unknown:?}");
    assert!(holds(&c.rig, &peers[1], 1, 1), "b reached one peer");
    c.rig.link.set(&peers[2], Mode::Up);
    assert!(!holds(&c.rig, &peers[2], 1, 1), "and not the other");
    std::thread::sleep(Duration::from_millis(1_300));
    // The own copy answers nobody for the close: only the peers' copies,
    // one holding b, decide where it ends.
    let own = c.rig.own.lock().unwrap().take();
    c.rig.link.set("w", Mode::Down);
    assert_eq!(c.committer.reopen_own(&shard(1)), OwnReopen::Ready);
    *c.rig.own.lock().unwrap() = own;
    c.rig.link.set("w", Mode::Up);
    assert!(
        matches!(state_of(&c.rig, 1), EnsembleState::Closed(_)),
        "{:?}",
        state_of(&c.rig, 1)
    );
    assert_eq!(replayed(&c), ["a", "b"], "the unknown entry is kept");
}

// docs/specs/ebs-own-reopen AC-5
#[test]
fn a_successor_closing_the_epoch_at_the_same_time_agrees_and_nothing_is_lost() {
    let mut both_sealed = 0u32;
    for _ in 0..8 {
        let c = crig(backing_off(), window(0));
        commit(&c, 1, "a", 1);
        commit(&c, 2, "x", 1);
        commit(&c, 1, "b", 2);
        // Seals are slow, so the two closes overlap.
        *c.rig.link.on_seal.lock().unwrap() =
            Some(Box::new(|_| std::thread::sleep(Duration::from_millis(5))));
        let seals = c.rig.link.calls[0].load(std::sync::atomic::Ordering::SeqCst);
        let (reopened, successor) = std::thread::scope(|s| {
            let successor = s.spawn(|| replayed(&c));
            let reopened = c.committer.reopen_own(&shard(1));
            (reopened, successor.join().unwrap())
        });
        assert_eq!(successor, ["a", "b"], "every acknowledged entry");
        assert_eq!(reopened, OwnReopen::Ready);
        let EnsembleState::Closed(last) = state_of(&c.rig, 1) else {
            panic!("{:?}", state_of(&c.rig, 1));
        };
        assert_eq!(last, Some(2), "one close, at the last acknowledged entry");
        *c.rig.link.on_seal.lock().unwrap() = None;
        // One close seals three copies: more means both closes sealed.
        if c.rig.link.calls[0]
            .load(std::sync::atomic::Ordering::SeqCst)
            .saturating_sub(seals)
            > 3
        {
            both_sealed = both_sealed.saturating_add(1);
        }
        // The node writes on in an epoch nobody sealed.
        commit(&c, 2, "y", 2);
        assert_eq!(state_of(&c.rig, 2), EnsembleState::Open);
        assert_eq!(replayed(&c), ["a", "b"]);
    }
    assert!(both_sealed > 0, "the two closes never overlapped");
}
