//! When a host snapshots its registers and cuts its log: by entry count,
//! or by the bytes its log holds against the registers' size, so a log
//! never grows past a multiple of the state it rebuilds.

use super::{Host, HostError};
use crate::snapshot::{self, Meta};

/// The default `snapshot_log_bytes`.
pub const SNAPSHOT_LOG_BYTES: u64 = 16 << 20;

/// How a host treats its disk.
#[derive(Clone, Debug)]
pub struct Settings {
    /// A snapshot is taken when this many entries were applied since the
    /// last (0 for never).
    pub snapshot_every: u64,
    /// A snapshot is taken when the entries applied since the last hold
    /// this many bytes, or the registers' size if that is larger (0 for
    /// never). Held off while a follower is sent a snapshot, until four
    /// times that.
    pub snapshot_log_bytes: u64,
    /// Bytes of a snapshot file sent in one message.
    pub snapshot_chunk: usize,
    /// Bytes a log segment grows to.
    pub segment_bytes: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            snapshot_every: 100_000,
            snapshot_log_bytes: SNAPSHOT_LOG_BYTES,
            snapshot_chunk: 1 << 20,
            segment_bytes: crate::wal::SEGMENT_BYTES,
        }
    }
}

impl Host {
    pub(super) fn maybe_snapshot(&mut self) -> Result<(), HostError> {
        let (index, term, digest, members) = self.raft.snapshot_point();
        // After an install the file for its index is already on disk.
        let covered = self.raft.snapshot_index();
        if covered > self.cut_at {
            self.wal.compact_to(covered)?;
            snapshot::prune(self.disk.as_ref(), covered)?;
            self.cut_at = covered;
        }
        if index <= covered || !self.snapshot_due(index, covered) {
            return Ok(());
        }
        let meta = Meta {
            index,
            term,
            digest,
            members,
        };
        snapshot::write(self.disk.as_ref(), meta, self.raft.kv(), true)?;
        self.raft.compact(index);
        self.wal.compact_to(index)?;
        snapshot::prune(self.disk.as_ref(), index)?;
        self.cut_at = index;
        Ok(())
    }

    // Due by entry count, or by the bytes the log holds against the
    // registers' size: a log never grows past a multiple of the state it
    // rebuilds, however small or large its entries are.
    fn snapshot_due(&self, index: u64, covered: u64) -> bool {
        let every = self.settings.snapshot_every;
        if every > 0 && index >= covered.saturating_add(every) {
            return true;
        }
        let floor = self.settings.snapshot_log_bytes;
        if floor == 0 {
            return false;
        }
        let state = u64::try_from(self.raft.kv().bytes()).unwrap_or(u64::MAX);
        let bound = state.max(floor);
        let logged = self.raft.applied_bytes();
        logged >= bound && (!self.raft.sending_snapshot() || logged >= bound.saturating_mul(4))
    }
}
