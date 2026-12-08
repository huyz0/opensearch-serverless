//! What a holder measures of its disk for its disk class
//! (docs/specs/ebs-disk-weights): the filesystem's room under the copies,
//! and the share of the local copies' bounds that pins take. The evictable
//! reader cache is not counted: a full cache with no pins is room.

use std::sync::PoisonError;

use super::LocalCopies;
use crate::disk_class::Use;

impl LocalCopies {
    /// The disk's use now: one statvfs, and the pins' counts kept as they
    /// change, so no walk under the pins' lock.
    #[must_use]
    pub fn disk_use(&self) -> Use {
        let fs = self.local.space().map(|s| (s.free, s.total));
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
}
