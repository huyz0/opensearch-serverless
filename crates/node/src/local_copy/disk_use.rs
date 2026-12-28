//! What a holder measures of its disk for its disk class
//! (docs/specs/ebs-disk-weights): the filesystem's room under the copies,
//! and the share of the local copies' bounds that pins take. The evictable
//! reader cache is not counted: a full cache with no pins is room.

use std::sync::atomic::AtomicU64;
use std::sync::{Mutex, PoisonError};

use oss_format::DiskClass;

use super::LocalCopies;
use crate::disk_class::{Marks, Use, raw};

/// The watermarks a holder checks each confirmation against, as the
/// settings last said.
#[derive(Default)]
pub(super) struct Disk {
    marks: Mutex<Marks>,
    /// Held shards shed past the high mark (docs/specs/ebs-disk-shed).
    pub(super) shed: AtomicU64,
    /// The bytes those sheds let go of.
    pub(super) shed_bytes: AtomicU64,
    /// Sheds given up because the shard's pin log could not be removed.
    pub(super) shed_failed: AtomicU64,
    /// Shards kept on node disks whose superseded sets a shed dropped.
    pub(super) superseded: AtomicU64,
    /// Shards kept on node disks shed after other holders kept them.
    pub(super) copied_first: AtomicU64,
    /// Unit tests: the free bytes the filesystem is taken to have.
    #[cfg(test)]
    pub(super) free: Mutex<Option<u64>>,
}

impl LocalCopies {
    /// What the copies' directory has asked of its disk for extent files
    /// (docs/specs/ebs-cost-meter): copies and scrub repairs written and
    /// synced, ranges read for searches, peers and the scrub (so the
    /// scrub's own byte count is a part of these reads, never added to
    /// them). The pin logs' syncs are in
    /// [`Stats::pin_syncs`](super::Stats::pin_syncs).
    #[must_use]
    pub fn disk_ops(&self) -> oss_blob::fs::DiskCount {
        self.local.disk()
    }

    /// The disk's use now: one statvfs, and the pins' counts kept as they
    /// change, so no walk under the pins' lock.
    #[must_use]
    pub fn disk_use(&self) -> Use {
        let fs = self.space();
        let pins = self
            .shared
            .pins
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (stored, pinned_bytes) = (pins.stored, pins.bytes);
        drop(pins);
        #[allow(clippy::cast_precision_loss, clippy::float_arithmetic)]
        // ARITH: shares of finite counts, as f64; a zero bound is no share.
        let share = |n: u64, of: u64| if of > 0 { n as f64 / of as f64 } else { 0.0 };
        let stored = u64::try_from(stored).unwrap_or(u64::MAX);
        let cap = u64::try_from(self.pin_cap()).unwrap_or(u64::MAX);
        // `stored` counts an extent once a set it is in: the count the
        // pins' share is enforced on, so the share is full when pins are
        // refused.
        let pinned = share(stored, cap).max(share(pinned_bytes, self.extents.max_bytes()));
        // The reader cache's bytes on disk can be evicted: room, not use.
        let evictable = self.extents.bytes().saturating_sub(pinned_bytes);
        Use {
            fs,
            pinned,
            evictable,
        }
    }

    /// Sets the watermarks confirmations are checked against.
    pub fn set_marks(&self, marks: Marks) {
        *self
            .shared
            .disk
            .marks
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = marks;
    }

    /// Whether the filesystem is past flood stage now, measured afresh: a
    /// holder refuses before any GET, whatever its lease last said. The
    /// pins' share is left to the pins' own cap, so an increment that fits
    /// is still taken.
    pub(super) fn past_flood(&self) -> bool {
        let marks = *self
            .shared
            .disk
            .marks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !marks.enabled {
            return false;
        }
        let used = Use {
            pinned: 0.0,
            ..self.disk_use()
        };
        raw(used, marks) == DiskClass::Flood
    }

    /// Whether the disk is past the high mark now, measured afresh, as the
    /// shed measures it; never when the marks are off.
    #[must_use]
    pub fn past_high(&self) -> bool {
        let marks = *self
            .shared
            .disk
            .marks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        marks.enabled
            && matches!(
                raw(self.disk_use(), marks),
                DiskClass::High | DiskClass::Flood
            )
    }

    /// Whether the filesystem has fewer than `len` bytes free: a failed
    /// write of that many is taken as a full disk (ENOSPC), not a fault.
    pub(super) fn short_of(&self, len: u64) -> bool {
        self.space().is_some_and(|(free, _)| free < len)
    }

    /// The filesystem's free and total bytes under the copies.
    /// Unit tests: takes the filesystem to have `free` bytes (at most its
    /// size), or measures it again with `None`.
    #[cfg(test)]
    pub(crate) fn assume_free(&self, free: Option<u64>) {
        *self
            .shared
            .disk
            .free
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = free;
    }

    fn space(&self) -> Option<(u64, u64)> {
        let space = self.local.space().map(|s| (s.free, s.total));
        #[cfg(test)]
        if let Some(free) = *self
            .shared
            .disk
            .free
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
        {
            return space.map(|(_, total)| (free.min(total), total));
        }
        space
    }
}
