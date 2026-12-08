//! A long search handing its unsearched segments to idle cores
//! (`serverless.search.segment_slices`).
//!
//! A shard with many segments is searched one segment after another on the
//! search's own thread. With the setting above 1 a search that turns out to
//! be long splits what it has not reached into slices that run at the same
//! time, and reduces them to one answer: the same hits in the same order
//! and, below the total-hits limit, the same count. The storage requests do
//! not change: the same segments are read.
//!
//! It is adaptive, so that nothing short pays for it. A search keeps its
//! thread until it has run `AFTER` and, by the share of documents covered,
//! still has `MIN_LEFT` to go; and it takes no more slices than the cores
//! the other searches in flight leave idle, so a loaded node searches as it
//! always did.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use lucene_search::collector::{TopDocsCollector, TotalHitsRelation};
use lucene_search::collectors::CollectorManager;
use lucene_search::index_searcher::Escalation;
use lucene_search::{ScoreDoc, TotalHits};

use crate::search::Hit;

/// The most slices a search splits into; 1 never splits. Process-wide: a
/// node sets it from its setting before each search.
static MAX_SLICES: AtomicUsize = AtomicUsize::new(1);

/// How long a search runs alone before it may split, in microseconds. On the
/// 4-core emulator a hand-off cost a 0.2 ms query half again.
static AFTER: AtomicU64 = AtomicU64::new(500);

/// How long a search must still have to go by the share of documents it has
/// covered, in microseconds, for a split to repay the wake of the pool's
/// threads and each slice's own top window: a 1.4 ms query lost a quarter
/// to a split at 0.5 ms, while queries with 2.5 ms left gained 1.7x.
static MIN_LEFT: AtomicU64 = AtomicU64::new(1_500);

/// The most slices of one shard's search, at least 1.
pub fn set_max_slices(slices: usize) {
    MAX_SLICES.store(slices.max(1), Ordering::Relaxed);
}

/// The most slices of one shard's search now.
pub fn max_slices() -> usize {
    MAX_SLICES.load(Ordering::Relaxed)
}

/// Overrides when a search splits, for tests that need a short search to.
#[doc(hidden)]
pub fn set_escalation_micros(after: u64, min_left: u64) {
    AFTER.store(after, Ordering::Relaxed);
    MIN_LEFT.store(min_left, Ordering::Relaxed);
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

/// When a search hands its unsearched segments on.
pub(crate) fn escalation() -> Escalation {
    Escalation {
        after: Duration::from_micros(AFTER.load(Ordering::Relaxed)),
        min_left: Duration::from_micros(MIN_LEFT.load(Ordering::Relaxed)),
        slices: slices_now,
        step: 4,
    }
}

/// Searches that were split, since the process started.
static SPLITS: AtomicU64 = AtomicU64::new(0);

/// Counts one search or aggregation pass that was split.
pub(crate) fn count_split() {
    SPLITS.fetch_add(1, Ordering::Relaxed);
}

/// How many searches were split, since the process started.
#[doc(hidden)]
pub fn splits() -> u64 {
    SPLITS.load(Ordering::Relaxed)
}

/// A top-`window` collector for each slice, reduced to the best `window` and
/// the summed count: a lower bound when any slice's was.
pub(crate) struct TopManager {
    pub window: usize,
    pub limit: u64,
}

impl CollectorManager for TopManager {
    type Collector = TopDocsCollector;
    type Output = (Vec<ScoreDoc>, TotalHits);

    fn new_collector(&self) -> lucene_search::Result<TopDocsCollector> {
        Ok(TopDocsCollector::with_total_hits_threshold(
            self.window,
            self.limit,
        ))
    }

    fn reduce(
        &self,
        collectors: Vec<TopDocsCollector>,
    ) -> lucene_search::Result<(Vec<ScoreDoc>, TotalHits)> {
        if collectors.len() > 1 {
            SPLITS.fetch_add(1, Ordering::Relaxed);
        }
        let mut value = 0u64;
        let mut relation = TotalHitsRelation::EqualTo;
        // ALLOC: at most `window` hits a collector; the collectors are at
        // most `memory_cap`, covered by the search's reserved window.
        let mut hits: Vec<ScoreDoc> = Vec::new();
        for c in &collectors {
            let total = c.total_hits();
            value = value.saturating_add(total.value);
            if total.relation != TotalHitsRelation::EqualTo {
                relation = total.relation;
            }
            hits.extend_from_slice(c.top_docs());
        }
        // The best score first, the lower document first among equals: what
        // one collector over every segment keeps.
        hits.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.doc_id.cmp(&b.doc_id)));
        hits.truncate(self.window);
        Ok((hits, TotalHits { value, relation }))
    }
}

#[cfg(test)]
#[path = "search_slices_tests.rs"]
mod tests;
