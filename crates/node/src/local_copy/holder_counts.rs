//! What a holder's own copies fetched for confirmations: GETs sent, runs
//! copied and their bytes, from the object store (docs/specs/ebs-open-items,
//! O4). The reader worker's copies are not counted here.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::copy_confirm::HolderCopies;

/// A holder's copy counters since start.
#[derive(Debug, Default)]
pub(super) struct HolderCounts {
    /// GETs: each run fetched, and each copy that failed past the room
    /// check (a refusal for room, or a file already on disk, sends none).
    gets: AtomicU64,
    /// Runs fetched whole.
    runs: AtomicU64,
    /// Bytes those runs fetched.
    bytes: AtomicU64,
}

impl HolderCounts {
    /// Counts `runs` fetched, of `bytes` in all.
    pub(super) fn copied(&self, runs: usize, bytes: u64) {
        let runs = u64::try_from(runs).unwrap_or(u64::MAX);
        self.gets.fetch_add(runs, Ordering::Relaxed);
        self.runs.fetch_add(runs, Ordering::Relaxed);
        self.bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    /// Counts a copy that failed after its GET was sent.
    pub(super) fn failed_get(&self) {
        self.gets.fetch_add(1, Ordering::Relaxed);
    }
}

impl super::LocalCopies {
    /// What this holder's copies for confirmations fetched since start.
    #[must_use]
    pub fn holder_copies(&self) -> HolderCopies {
        let c = self.holders.counts();
        HolderCopies {
            gets: c.gets.load(Ordering::Relaxed),
            runs: c.runs.load(Ordering::Relaxed),
            bytes: c.bytes.load(Ordering::Relaxed),
        }
    }
}
