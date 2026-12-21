//! What the quorum log's writer side has done, as counters.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// A snapshot of the counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QuorumStats {
    /// Epochs opened.
    pub epochs_opened: u64,
    /// Opens refused because the own replica was not open.
    pub refused_not_ready: u64,
    /// Opens refused because closing an earlier open epoch failed.
    pub refused_previous: u64,
    /// Opens refused for zones or peers.
    pub refused_zones: u64,
    /// Opens refused by the register.
    pub refused_register: u64,
    /// Opens refused because the log ended.
    pub refused_terminal: u64,
    /// Appends acked.
    pub landed: u64,
    /// Appends whose quorum stayed unknown with the epoch kept.
    pub unknown: u64,
    /// Epochs ended.
    pub ended: u64,
    /// Earlier epochs this log closed, or found closed by a successor once
    /// it sealed: its own ended ones and a previous process's.
    pub closed: u64,
    /// Epochs the register kept after the last open (64 at most; slice 4
    /// collects them).
    pub epochs_held: u64,
    /// Epochs of this process dropped from the register once complete.
    pub forgotten: u64,
    /// Entries sent again to a replica behind.
    pub resent: u64,
    /// Peers that stopped counting for their fragment.
    pub peers_lost: u64,
    /// Peers left out of a window: a run still out, or lost.
    pub peers_skipped: u64,
    /// Runs out to the fragment's replicas now, not yet answered: a gauge,
    /// zero once every run sent has its answer.
    pub runs_out: u64,
    /// Appends acked with one peer, and with both.
    pub acks_one: u64,
    /// See [`QuorumStats::acks_one`].
    pub acks_two: u64,
    /// Epochs rolled past a failing peer.
    pub rolled: u64,
    /// Rolls not made: no new full set answered.
    pub roll_skipped_no_set: u64,
    /// Rolls not made: the register held too many epochs.
    pub roll_skipped_bound: u64,
    /// Epochs rolled because their trim point held too many bytes.
    pub rolled_held: u64,
    /// Idle epochs rolled past a failing peer by the upkeep (counted in
    /// `rolled` too).
    pub rolled_idle: u64,
    /// Epochs rolled so a shard of this process could reopen from its own
    /// log (counted in `rolled` too).
    pub rolled_reopen: u64,
    /// Earlier epochs of a previous process closed on the own copy's proof
    /// alone, no seal quorum answering (docs/specs/ebs-own-force-close;
    /// counted in `closed` too).
    pub closed_own_forced: u64,
    /// Epochs opened with both peers in one zone, fewer than two other
    /// zones answering (docs/specs/ebs-zone-loss-writes).
    pub degraded_opens: u64,
    /// Roll sets prepared whose replacement peer shares the remaining
    /// peer's zone (the open may still choose afresh if the set went stale).
    pub degraded_rolls: u64,
    /// Degraded epochs ended to go back to three zones.
    pub degraded_returns: u64,
    /// Whether the epoch last opened has both peers in one zone.
    pub degraded: bool,
    /// The log ended and opens no epoch.
    pub terminal: bool,
}

#[derive(Default)]
pub(super) struct Counters {
    pub(super) epochs_opened: AtomicU64,
    pub(super) refused_not_ready: AtomicU64,
    pub(super) refused_previous: AtomicU64,
    pub(super) refused_zones: AtomicU64,
    pub(super) refused_register: AtomicU64,
    pub(super) refused_terminal: AtomicU64,
    pub(super) landed: AtomicU64,
    pub(super) unknown: AtomicU64,
    pub(super) ended: AtomicU64,
    pub(super) closed: AtomicU64,
    pub(super) epochs_held: AtomicU64,
    pub(super) forgotten: AtomicU64,
    pub(super) peers_skipped: AtomicU64,
    pub(super) acks_one: AtomicU64,
    pub(super) acks_two: AtomicU64,
    pub(super) rolled: AtomicU64,
    pub(super) roll_skipped_no_set: AtomicU64,
    pub(super) roll_skipped_bound: AtomicU64,
    pub(super) rolled_held: AtomicU64,
    pub(super) rolled_idle: AtomicU64,
    pub(super) rolled_reopen: AtomicU64,
    pub(super) closed_own_forced: AtomicU64,
    pub(super) degraded_opens: AtomicU64,
    pub(super) degraded_rolls: AtomicU64,
    pub(super) degraded_returns: AtomicU64,
    /// Whether the epoch last opened has both peers in one zone.
    pub(super) degraded: AtomicBool,
    /// Mirrors `Live::terminal`, so stats never wait on an append.
    pub(super) terminal: AtomicBool,
}

pub(super) fn bump(counter: &AtomicU64) {
    counter.fetch_add(1, Ordering::Relaxed);
}

impl Counters {
    pub(super) fn snapshot(&self) -> QuorumStats {
        let g = |c: &AtomicU64| c.load(Ordering::Relaxed);
        QuorumStats {
            epochs_opened: g(&self.epochs_opened),
            refused_not_ready: g(&self.refused_not_ready),
            refused_previous: g(&self.refused_previous),
            refused_zones: g(&self.refused_zones),
            refused_register: g(&self.refused_register),
            refused_terminal: g(&self.refused_terminal),
            landed: g(&self.landed),
            unknown: g(&self.unknown),
            ended: g(&self.ended),
            closed: g(&self.closed),
            epochs_held: g(&self.epochs_held),
            forgotten: g(&self.forgotten),
            // Counted by the worker threads; filled in by `QuorumLog::stats`.
            resent: 0,
            peers_lost: 0,
            peers_skipped: g(&self.peers_skipped),
            // Read from the slots; filled in by `QuorumLog::stats`.
            runs_out: 0,
            acks_one: g(&self.acks_one),
            acks_two: g(&self.acks_two),
            rolled: g(&self.rolled),
            roll_skipped_no_set: g(&self.roll_skipped_no_set),
            roll_skipped_bound: g(&self.roll_skipped_bound),
            rolled_held: g(&self.rolled_held),
            rolled_idle: g(&self.rolled_idle),
            rolled_reopen: g(&self.rolled_reopen),
            closed_own_forced: g(&self.closed_own_forced),
            degraded_opens: g(&self.degraded_opens),
            degraded_rolls: g(&self.degraded_rolls),
            degraded_returns: g(&self.degraded_returns),
            degraded: self.degraded.load(Ordering::Relaxed),
            terminal: self.terminal.load(Ordering::Relaxed),
        }
    }
}
