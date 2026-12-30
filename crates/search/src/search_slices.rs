//! An aggregation pass split across idle cores
//! (`serverless.search.segment_slices`, ADR 0174).
//!
//! With the setting above 1, a pass whose aggregations merge exactly splits
//! a shard's segments into slices that run at the same time and reduces
//! them to one answer; the storage requests do not change. It takes no more
//! slices than the cores the other searches in flight leave idle, so a
//! loaded node aggregates as it always did. A search for hits is one
//! collector over the segments in order, as Lucene's `IndexSearcher`
//! without an executor, whatever the setting.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use lucene_search::ScoreDoc;

use crate::search::Hit;

/// The most slices a search splits into; 1 never splits. Process-wide: a
/// node sets it from its setting before each search.
static MAX_SLICES: AtomicUsize = AtomicUsize::new(1);

/// The most slices of one shard's search, at least 1.
pub fn set_max_slices(slices: usize) {
    MAX_SLICES.store(slices.max(1), Ordering::Relaxed);
}

/// The most slices of one shard's search now.
pub fn max_slices() -> usize {
    MAX_SLICES.load(Ordering::Relaxed)
}

/// The cores the slices' pool has: rayon's default, one thread a core.
fn cores() -> usize {
    static CORES: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CORES.get_or_init(|| std::thread::available_parallelism().map_or(1, usize::from))
}

/// Shard searches running now, in this process.
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

/// Counts one shard search as running until dropped.
pub(crate) struct InFlight;

impl InFlight {
    pub(crate) fn enter() -> Self {
        IN_FLIGHT.fetch_add(1, Ordering::Relaxed);
        Self
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The most collectors a search may hold, whatever the setting: each keeps
/// a window of [`ScoreDoc`]s, and a search reserves one [`Hit`]'s bytes for
/// every hit of its window, so the collectors' windows (and the reduce's
/// copy of them) are covered by that reservation while they are no more
/// than a hit is of a `ScoreDoc`.
fn memory_cap() -> usize {
    std::mem::size_of::<Hit>()
        .checked_div(std::mem::size_of::<ScoreDoc>())
        .unwrap_or(1)
        .max(1)
}

/// How many slices a search may split into now: at most the setting, the
/// reserved memory's cap, and one more than the cores the other searches
/// leave idle (the search's own thread is one of them). Asked when a
/// search is about to hand its segments on, not when it starts, so it
/// follows the load of that moment. 1 means it does not split.
pub(crate) fn slices_now() -> usize {
    let setting = max_slices();
    if setting < 2 {
        return 1;
    }
    let idle = cores().saturating_sub(IN_FLIGHT.load(Ordering::Relaxed));
    setting.min(memory_cap()).min(idle.saturating_add(1))
}

/// Aggregation passes that were split, since the process started.
static SPLITS: AtomicU64 = AtomicU64::new(0);

/// Counts one search or aggregation pass that was split.
pub(crate) fn count_split() {
    SPLITS.fetch_add(1, Ordering::Relaxed);
}

/// How many aggregation passes were split, since the process started.
#[doc(hidden)]
pub fn splits() -> u64 {
    SPLITS.load(Ordering::Relaxed)
}

#[cfg(test)]
#[path = "search_slices_tests.rs"]
mod tests;
