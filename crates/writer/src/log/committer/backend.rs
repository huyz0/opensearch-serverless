//! Where a committer writes its windows (docs/specs/ebs-quorum-writer W1):
//! the S3 log, or the quorum log of `ebs` shards.

use std::sync::Arc;

use oss_format::NodeLogEpoch;

use super::{CommitterConfig, EpochLease, Inner, NodeLogCommitter, Refusal, ShardAdmission};
use crate::log::quorum::{QuorumLog, QuorumStats};
use crate::log::{NodeLogStore, OwnCopy};

/// The log a committer appends to.
pub(crate) enum Backend {
    /// One blob a window in the node's S3 log, epochs recorded in the lease.
    S3,
    /// One entry a window on the writer's replica and two peers.
    Quorum(Box<QuorumLog>),
}

impl Backend {
    pub(crate) fn is_quorum(&self) -> bool {
        matches!(self, Self::Quorum(_))
    }
}

/// The most record bytes a quorum window holds: half a replica frame.
const MAX_WINDOW_BYTES: u64 = (oss_quorum_log::MAX_FRAME / 2) as u64;

/// The quorum log's epochs live in its register: nothing goes in the lease.
struct NoLease;

impl EpochLease for NoLease {
    fn record(&self, _epochs: &[NodeLogEpoch]) -> Result<(), Refusal> {
        Ok(())
    }
}

impl NodeLogCommitter {
    /// A committer writing `log`, the quorum log. `store` names the node
    /// in the entries it encodes and is never written. Its positions are
    /// never given to the lease: it lists none, deletes none, pins none.
    /// Its windows hold at most half a replica frame of records.
    pub fn quorum(
        store: NodeLogStore,
        log: QuorumLog,
        admission: Box<dyn ShardAdmission>,
        config: CommitterConfig,
    ) -> Self {
        // A window's entry must fit a replica's frame, with room for the
        // encoding around its records.
        let config = CommitterConfig {
            max_bytes: config.max_bytes.min(MAX_WINDOW_BYTES),
            ..config
        };
        // ALLOC: one zero-sized lease, once a committer.
        let lease = Box::new(NoLease);
        // ALLOC: the log, once a committer.
        let log = Box::new(log);
        Self::with_backend(store, 0, lease, admission, config, Backend::Quorum(log))
    }

    /// How windows close now: the configuration given, except that a
    /// quorum committer's window is the quorum log's, never paced.
    pub(super) fn window_config(&self) -> CommitterConfig {
        match &self.backend {
            Backend::S3 => self.config,
            Backend::Quorum(log) => CommitterConfig {
                window: log.window(),
                put_interval: std::time::Duration::ZERO,
                ..self.config
            },
        }
    }

    /// Whether this committer writes the quorum log.
    pub fn is_quorum(&self) -> bool {
        self.backend.is_quorum()
    }

    /// The quorum log's counters, on a quorum committer.
    pub fn quorum_stats(&self) -> Option<QuorumStats> {
        match &self.backend {
            Backend::Quorum(log) => Some(log.stats()),
            Backend::S3 => None,
        }
    }

    /// Whether this process's quorum log opened, or may have opened, the
    /// epoch whose opener nonce is `nonce`; false on an S3 committer.
    #[must_use]
    pub fn quorum_wrote(&self, nonce: &[u8; 16]) -> bool {
        match &self.backend {
            Backend::Quorum(log) => log.wrote(nonce),
            Backend::S3 => false,
        }
    }

    /// What the reader of this node's own log asks of this committer to
    /// close a previous process's epoch on the own copy's proof
    /// (docs/specs/ebs-own-force-close): its own replica's incarnation, its
    /// peers' leases, and each such close counted, then told to `forced`.
    #[must_use]
    pub fn quorum_own_copy(
        self: &Arc<Self>,
        forced: Box<dyn Fn(u64, Option<u64>) + Send + Sync>,
    ) -> OwnCopy {
        let (incarnation, lapsed, counted) = (Arc::clone(self), Arc::clone(self), Arc::clone(self));
        OwnCopy {
            // ALLOC: one closure, the reader of this node's own log.
            incarnation: Box::new(move || match &incarnation.backend {
                Backend::Quorum(log) => log.own_incarnation(),
                Backend::S3 => None,
            }),
            // ALLOC: one closure, the reader of this node's own log.
            lapsed: Box::new(move |node| match &lapsed.backend {
                Backend::Quorum(log) => log.peer_lapsed(node),
                Backend::S3 => true,
            }),
            // ALLOC: one closure, the reader of this node's own log.
            forced: Box::new(move |epoch, last| {
                if let Backend::Quorum(log) = &counted.backend {
                    log.note_own_forced();
                }
                forced(epoch, last);
            }),
        }
    }

    /// Changes how the quorum log waits, on a quorum committer; the next
    /// append reads it.
    pub fn set_quorum_config(&self, config: crate::log::quorum::QuorumConfig) {
        if let Backend::Quorum(log) = &self.backend {
            log.set_config(config);
        }
    }

    /// The quorum epoch being written, opening it on the register if there
    /// is none (closing an ended one first). Once the log has ended, every
    /// window fails here.
    pub(super) fn open_quorum_epoch(&self, log: &QuorumLog) -> Result<u64, Refusal> {
        if let Some(current) = self.lock().current {
            return Ok(current);
        }
        log.note_complete(&self.take_complete_quorum());
        let opened = log.open_epoch();
        let closed = log.take_closed();
        let mut inner = self.lock();
        apply_closed(&mut inner, closed);
        let epoch = opened.map_err(|e| Arc::new(e) as Refusal)?;
        if let std::collections::btree_map::Entry::Vacant(slot) = inner.epochs.entry(epoch) {
            slot.insert(crate::log::epochs::EpochState::default());
            self.timings
                .epochs_opened
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        inner.current = Some(epoch);
        Ok(epoch)
    }
}

impl NodeLogCommitter {
    /// Stops tracking the quorum epochs no longer written and holding
    /// nothing unpublished or retained, and returns them for the log to
    /// forget (docs/specs/ebs-quorum-upkeep U1). Runs leave tracking only
    /// by a publish covering them or by being cut above where their epoch
    /// closed, so such an epoch holds nothing a successor must replay.
    fn take_complete_quorum(&self) -> Vec<u64> {
        let mut inner = self.lock();
        let complete: Vec<u64> = inner
            .epochs
            .iter()
            .filter(|(_, state)| state.complete())
            .map(|(epoch, _)| *epoch)
            // ALLOC: the complete epochs, a handful.
            .collect();
        for epoch in &complete {
            inner.epochs.remove(epoch);
        }
        complete
    }

    /// The quorum log's upkeep, on a quorum committer: complete epochs
    /// handed to the log, a previous process's open epochs closed
    /// ([`QuorumLog::close_previous`]), and dropped from the register with a write of
    /// their own when no open wrote it for the log's `forget_idle`.
    /// Called by the node's upkeep thread, never under the committer's
    /// lock. The number of epochs dropped.
    pub fn quorum_upkeep(&self) -> usize {
        let Backend::Quorum(log) = &self.backend else {
            return 0;
        };
        log.note_complete(&self.take_complete_quorum());
        log.close_previous();
        self.span_upkeep();
        if !self.degraded_upkeep(log) {
            self.idle_roll_upkeep(log);
        }
        log.forget_due()
    }

    /// Moves a degraded epoch back to three zones once they are back
    /// (docs/specs/ebs-zone-loss-writes Z4): ended now while no window is
    /// queued or being written, with this lock held so none starts on it,
    /// and closed once the lock is let go; else rolled after its next
    /// landed append. Asked again each upkeep until it ends. Ending takes
    /// the log's lock under this one, which an open or a forget may hold
    /// across a register request: only on the upkeep a return is due.
    /// Whether a return was due, so no idle roll is tried on this upkeep.
    fn degraded_upkeep(&self, log: &QuorumLog) -> bool {
        let Some(epoch) = log.degraded_return_due() else {
            return false;
        };
        let mut inner = self.lock();
        if !inner.flushing && inner.windows.is_empty() && inner.current == Some(epoch) {
            if log.end_degraded(epoch) {
                if let Some(state) = inner.epochs.get_mut(&epoch) {
                    state.writing = false;
                }
                inner.current = None;
                drop(inner);
                log.close_ended();
            }
            return true;
        }
        drop(inner);
        log.request_return(epoch);
        true
    }

    /// Rolls an idle epoch past a failing peer (docs/specs/ebs-quorum-roll
    /// R-c). Only while no window is queued or being written: the
    /// replacement's incarnation calls run under the log's lock, not this
    /// one: new windows queue meanwhile, and an append already sent waits
    /// at most as long as behind an append-path roll (`ack_timeout` plus
    /// one transport timeout). Ended under this lock
    /// once the same epoch is still idle, and closed once it is let go. A
    /// window that came in meanwhile leaves the epoch to the append path,
    /// which uses the prepared set.
    fn idle_roll_upkeep(&self, log: &QuorumLog) {
        let idle = |inner: &Inner| !inner.flushing && inner.windows.is_empty();
        let current = {
            let inner = self.lock();
            if !idle(&inner) {
                return;
            }
            inner.current
        };
        if current.is_none() {
            return;
        }
        let Some(epoch) = log.idle_roll_ready() else {
            return;
        };
        let mut inner = self.lock();
        if idle(&inner) && inner.current == Some(epoch) && log.end_idle(epoch) {
            if let Some(state) = inner.epochs.get_mut(&epoch) {
                state.writing = false;
            }
            inner.current = None;
            drop(inner);
            log.close_ended();
        }
    }
}

impl NodeLogCommitter {
    /// On a quorum committer, the lowest epoch the register, as last read,
    /// keeps closed below its highest that an earlier process opened (any,
    /// once the register is half full) ([`QuorumLog::settling`]); no
    /// request.
    pub fn quorum_settling(&self) -> Option<u64> {
        match &self.backend {
            Backend::Quorum(log) => log.settling(),
            Backend::S3 => None,
        }
    }

    /// On a quorum committer, ends its log for a node leaving
    /// (docs/specs/ebs-quorum-retire): no epoch opens again, and the epoch
    /// being written is ended with this lock held, so no window starts on
    /// it, then closed once the lock is let go, each seal waiting at most
    /// `within` ([`QuorumLog::begin_retire`], [`QuorumLog::finish_retire`]).
    /// A window queued or being written leaves the epoch open. Whether no
    /// epoch of this process is left open; true on the S3 log.
    pub fn quorum_retire(&self, within: std::time::Duration) -> bool {
        let Backend::Quorum(log) = &self.backend else {
            return true;
        };
        let mut inner = self.lock();
        let idle = !inner.flushing && inner.windows.is_empty();
        let current = inner.current.filter(|_| idle);
        if !log.begin_retire(current) {
            return false;
        }
        if let Some(epoch) = current {
            if let Some(state) = inner.epochs.get_mut(&epoch) {
                state.writing = false;
            }
            inner.current = None;
        }
        drop(inner);
        let closed = log.finish_retire(within);
        apply_closed(&mut self.lock(), log.take_closed());
        closed
    }

    /// On a quorum committer, whether this process is still the node's
    /// current one, by a fresh register read ([`QuorumLog::still_current`]);
    /// false on the S3 log.
    pub fn quorum_still_current(&self) -> bool {
        match &self.backend {
            Backend::Quorum(log) => log.still_current(),
            Backend::S3 => false,
        }
    }

    /// Stops tracking every epoch at or below the register's floor that
    /// `forgot` no longer lists, but the one being written: the register
    /// drops an epoch only once nothing in it is unpublished, so nothing
    /// tracked of it is needed (docs/specs/ebs-quorum-upkeep U3). Shards
    /// whose only runs were there read as clean again. The log reads the
    /// register afresh at its next call. The number of epochs no longer
    /// tracked.
    pub fn quorum_forgotten(&self, forgot: &crate::log::Forgot) -> usize {
        let Backend::Quorum(log) = &self.backend else {
            return 0;
        };
        log.register_moved();
        let mut inner = self.lock();
        let current = inner.current;
        let gone: Vec<u64> = inner
            .epochs
            .keys()
            .copied()
            .filter(|e| *e <= forgot.floor && Some(*e) != current && !forgot.listed.contains(e))
            // ALLOC: the epochs no longer listed, a handful.
            .collect();
        for epoch in &gone {
            inner.epochs.remove(epoch);
        }
        gone.len()
    }
}

/// Marks each of `closed`, the epochs this process ended that closed since
/// with their last entries, closed, and cuts what it tracks above them.
pub(super) fn apply_closed(inner: &mut Inner, closed: Vec<(u64, Option<u64>)>) {
    for (epoch, last) in closed {
        if let Some(state) = inner.epochs.get_mut(&epoch) {
            state.closed = true;
            cut_above(&mut state.unpublished, last);
        }
    }
}

/// Drops what each shard tracks above `last` in a closed epoch (all of it
/// for an epoch closed empty): those entries are in no closed epoch, so no
/// takeover replays them, and their callers saw the windows fail
/// (docs/specs/ebs-quorum-takeover D9).
fn cut_above(
    unpublished: &mut std::collections::BTreeMap<
        oss_format::ShardKey,
        Vec<oss_format::OrdinalRange>,
    >,
    last: Option<u64>,
) {
    unpublished.retain(|_, runs| {
        match last {
            Some(last) => {
                runs.retain(|r| r.from <= last);
                for r in runs.iter_mut() {
                    r.to = r.to.min(last);
                }
            }
            None => runs.clear(),
        }
        !runs.is_empty()
    });
}
