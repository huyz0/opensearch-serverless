//! This process's complete epochs forgotten in the register
//! (docs/specs/ebs-quorum-upkeep U1).
//!
//! The committer hands over the epochs it opened, no longer writes and
//! holds nothing unpublished or retained of. They wait here until a
//! register write drops them: the next open's, or, when no open came for
//! the configured `forget_idle` ([`FORGET_IDLE`] by default), one write of
//! their own. Only epochs the register keeps
//! closed with this process's opener nonce go, never an open one and
//! never the register's highest, all under the log's lock, so the cached
//! register stays the one opens swap on.

use std::time::{Duration, Instant};

use oss_cluster::log_ensemble::{EnsembleError, EnsembleRead, Ensembles};
use oss_format::{EnsembleState, MAX_ENSEMBLE_EPOCHS};

use super::{Live, QuorumLog};

/// How long after the last register write of an open the complete epochs
/// get a write of their own.
pub const FORGET_IDLE: Duration = Duration::from_secs(60);

impl QuorumLog {
    /// Notes `epochs`, which this process opened and tracked from their
    /// open and which now hold nothing unpublished: they are dropped from
    /// the register by its next write. At most the register's epoch bound
    /// wait; past it the oldest notes go (their epochs stay for a coverage
    /// pass).
    pub fn note_complete(&self, epochs: &[u64]) {
        if epochs.is_empty() {
            return;
        }
        let mut live = self.live();
        for &epoch in epochs {
            if !live.complete.contains(&epoch) {
                if live.complete.len() >= MAX_ENSEMBLE_EPOCHS {
                    live.complete.remove(0);
                }
                // ALLOC: one entry a complete epoch, at most MAX_ENSEMBLE_EPOCHS.
                live.complete.push(epoch);
            }
        }
    }

    /// Drops the complete epochs from the register with a write of their
    /// own, when some wait and no open, and no earlier try, touched the
    /// register for the configured `forget_idle`: the number dropped. A
    /// conflict or failure keeps them for a later try, decided afresh from
    /// the register then. A process found deposed ends its log and writes
    /// nothing: its epochs may be what the newer process is replaying.
    /// Holds the log's lock through the register calls: appends wait, at
    /// most once a `forget_idle`.
    pub fn forget_due(&self) -> usize {
        let idle = self.config().forget_idle;
        let mut live = self.live();
        if live.terminal.is_some() || live.complete.is_empty() {
            return 0;
        }
        if live.written_at.is_some_and(|at| at.elapsed() < idle) {
            return 0;
        }
        live.written_at = Some(Instant::now());
        let Ok(ensembles) = Ensembles::new(self.state.as_ref(), &self.base, &self.node) else {
            return 0;
        };
        let read = match live.register.take() {
            Some(read) => read,
            None => match ensembles.read() {
                Ok(read) => read,
                Err(_) => return 0,
            },
        };
        if self.depose_if_found(&mut live, &read) {
            live.register = Some(read);
            return 0;
        }
        let forget = forgettable(&live, &read);
        if forget.is_empty() {
            settle(&mut live, read);
            return 0;
        }
        match ensembles.forget(&read, &forget) {
            Ok(after) => {
                let dropped = forget
                    .iter()
                    .filter(|(n, _)| after.epoch(*n).is_none())
                    .count();
                self.counted(dropped);
                settle(&mut live, after);
                dropped
            }
            Err(EnsembleError::Conflict(now) | EnsembleError::NotSeen(now)) => {
                self.depose_if_found(&mut live, &now);
                live.register = Some(now);
                0
            }
            Err(_) => 0,
        }
    }

    /// The lowest epoch the register, as this process last read it, keeps
    /// closed below its highest that this process's own forgets will not
    /// settle: one an earlier process opened, or, once the register holds
    /// half its epoch bound, any (this process's may hold runs of a shard
    /// taken from here). No request; `None` once the log ended or before
    /// it read the register.
    pub fn settling(&self) -> Option<u64> {
        let live = self.live();
        if live.terminal.is_some() {
            return None;
        }
        let read = live.register.as_ref()?;
        let highest = read.ensemble.epochs.iter().map(|e| e.epoch).max()?;
        let crowded = read.ensemble.epochs.len() >= MAX_ENSEMBLE_EPOCHS / 2;
        read.ensemble
            .epochs
            .iter()
            .filter(|e| e.epoch < highest && matches!(e.state, EnsembleState::Closed(_)))
            .filter(|e| crowded || !live.mine.contains(&e.opener))
            .map(|e| e.epoch)
            .min()
    }

    /// Reads the register afresh and keeps it as the one the next open
    /// swaps on: whether this process is still the node's current one. A
    /// process another opened an epoch above ends its log here, so a
    /// coverage pass never seals or takes what a newer process writes.
    /// False too for a process that never opened an epoch or that cannot
    /// read the register. Holds the log's lock through the read: appends
    /// wait for it, once a coverage try.
    pub fn still_current(&self) -> bool {
        let mut live = self.live();
        // A process that never opened an epoch cannot tell a newer one's.
        if live.terminal.is_some() || live.first_opened.is_none() {
            return false;
        }
        let Ok(ensembles) = Ensembles::new(self.state.as_ref(), &self.base, &self.node) else {
            return false;
        };
        let Ok(read) = ensembles.read() else {
            return false;
        };
        let deposed = self.depose_if_found(&mut live, &read);
        live.register = Some(read);
        !deposed
    }

    /// Forgets the register as last read, after a write by another hand
    /// (a coverage pass's forget): the next register call reads it afresh,
    /// and [`QuorumLog::settling`] answers `None` until then.
    pub fn register_moved(&self) {
        self.live().register = None;
    }

    /// Counts epochs dropped by a register write.
    pub(super) fn counted(&self, dropped: usize) {
        let dropped = u64::try_from(dropped).unwrap_or(u64::MAX);
        self.counters
            .forgotten
            .fetch_add(dropped, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The complete epochs `read` keeps closed with an opener this process
/// wrote: what a register write may drop.
pub(super) fn forgettable(live: &Live, read: &EnsembleRead) -> Vec<(u64, [u8; 16])> {
    live.complete
        .iter()
        .filter_map(|&n| read.epoch(n))
        .filter(|e| matches!(e.state, EnsembleState::Closed(_)) && live.mine.contains(&e.opener))
        .map(|e| (e.epoch, e.opener))
        // ALLOC: at most MAX_ENSEMBLE_EPOCHS pairs.
        .collect()
}

/// Keeps `read` as the register, the nonces and complete epochs it still
/// holds; one it no longer holds is done.
pub(super) fn settle(live: &mut Live, read: EnsembleRead) {
    live.complete.retain(|&n| read.epoch(n).is_some());
    super::open::keep_held(&mut live.mine, &read);
    live.register = Some(read);
}
