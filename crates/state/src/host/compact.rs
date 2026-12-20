//! When a host snapshots its registers and cuts its log: by entry count,
//! or by the bytes its log holds against the registers' size, so a log
//! never grows past a multiple of the state it rebuilds.
//!
//! A host told to write snapshots elsewhere hands each one off as a
//! [`SnapshotJob`] (a copy of the registers, which shares their values)
//! and goes on applying; the log is cut only once the caller reports the
//! file written and synced.

use std::io;
use std::sync::Arc;

use super::{Host, HostError};
use crate::disk::Disk;
use crate::kv::Kv;
use crate::raft::Bug;
use crate::snapshot::{self, Meta};

/// A snapshot to write away from the replica's thread.
pub struct SnapshotJob {
    disk: Arc<dyn Disk>,
    meta: Meta,
    kv: Kv,
}

impl SnapshotJob {
    /// The index the snapshot covers.
    #[must_use]
    pub fn index(&self) -> u64 {
        self.meta.index
    }

    /// Writes and syncs the file; then hand the result to
    /// [`Host::snapshot_written`].
    ///
    /// # Errors
    /// The disk failed.
    pub fn run(self) -> io::Result<()> {
        snapshot::write(self.disk.as_ref(), self.meta, &self.kv, true)
    }
}

impl std::fmt::Debug for SnapshotJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SnapshotJob")
            .field("index", &self.meta.index)
            .finish_non_exhaustive()
    }
}

/// The default `snapshot_log_bytes`.
pub const SNAPSHOT_LOG_BYTES: u64 = 16 << 20;

/// The default `inline_below`.
pub const INLINE_BELOW: u64 = 8 << 20;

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
    /// A host that writes snapshots elsewhere still writes one itself
    /// while its registers hold fewer bytes than this: a small file costs
    /// the driver less than the hand-off costs the node (0 hands every
    /// snapshot off).
    pub inline_below: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            snapshot_every: 100_000,
            snapshot_log_bytes: SNAPSHOT_LOG_BYTES,
            snapshot_chunk: 1 << 20,
            segment_bytes: crate::wal::SEGMENT_BYTES,
            inline_below: INLINE_BELOW,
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
        if self.writing.is_some() || index <= covered || !self.snapshot_due(index, covered) {
            return Ok(());
        }
        let meta = Meta {
            index,
            term,
            digest,
            members,
        };
        if self.elsewhere && !self.small(self.settings.inline_below) {
            self.job = Some(SnapshotJob {
                disk: Arc::clone(&self.disk),
                meta,
                // ALLOC: the group's keys and map nodes, once per snapshot;
                // the values are shared.
                kv: self.raft.kv().clone(),
            });
            self.writing = Some(index);
            if self.raft.planted(Bug::CutBeforeSnapshotWritten) {
                self.cut(index)?;
            }
            return Ok(());
        }
        snapshot::write(self.disk.as_ref(), meta, self.raft.kv(), true)?;
        self.cut(index)
    }

    // Cuts the log behind a snapshot at `index` that is on disk.
    pub(super) fn cut(&mut self, index: u64) -> Result<(), HostError> {
        self.raft.compact(index);
        self.wal.compact_to(index)?;
        snapshot::prune(self.disk.as_ref(), index)?;
        self.cut_at = index;
        Ok(())
    }

    /// From now on snapshots are handed off as jobs (taken with
    /// [`Host::take_snapshot_job`]) instead of written on this thread.
    pub fn write_snapshots_elsewhere(&mut self) {
        self.elsewhere = true;
    }

    /// The snapshot to write, when one fell due.
    pub fn take_snapshot_job(&mut self) -> Option<SnapshotJob> {
        self.job.take()
    }

    /// The index of the snapshot handed off and not yet reported written.
    #[must_use]
    pub fn snapshot_in_flight(&self) -> Option<u64> {
        self.writing
    }

    /// The snapshot at `index` was written (or failed): the log is cut
    /// behind it, unless a newer snapshot arrived meanwhile, which makes
    /// its file one to delete.
    ///
    /// # Errors
    /// The write or the cut failed; the host is finished.
    pub fn snapshot_written(
        &mut self,
        index: u64,
        written: io::Result<()>,
    ) -> Result<(), HostError> {
        if self.failed {
            return Err(HostError::Io(io::Error::other("the host failed earlier")));
        }
        if self.writing != Some(index) {
            return Ok(());
        }
        self.writing = None;
        let covered = self.raft.snapshot_index();
        let done = if index > covered {
            written
                .map_err(HostError::from)
                .and_then(|()| self.cut(index))
        } else {
            // A newer snapshot was installed meanwhile; its prune may have
            // taken this file mid-write, so how the write went is moot.
            let name = snapshot::name(index);
            match self.disk.names() {
                Ok(names) if index < covered && names.contains(&name) => {
                    self.disk.remove(&name).map_err(HostError::from)
                }
                Ok(_) => Ok(()),
                Err(e) => Err(HostError::from(e)),
            }
        };
        if done.is_err() {
            self.failed = true;
        }
        done
    }

    // Whether the registers hold fewer than `below` bytes.
    fn small(&self, below: u64) -> bool {
        u64::try_from(self.raft.kv().bytes()).is_ok_and(|bytes| bytes < below)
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
