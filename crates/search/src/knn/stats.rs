//! What this process has counted of `knn` queries, for the plugin's stats API.
//!
//! One relaxed atomic add a `knn` node run; nothing is allocated and no
//! request is made. The counters are process-wide because the stats API
//! answers for the node.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::dsl::queries::knn::Mode;

/// Counts of the `knn` queries run.
#[derive(Debug, Default)]
pub struct Counters {
    queries: AtomicU64,
    filtered: AtomicU64,
}

/// A copy of the counters at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Snapshot {
    /// `knn` nodes run, with or without a filter.
    pub queries: u64,
    /// Of those, the ones that carried a `filter`.
    pub filtered: u64,
}

/// The process's query counts grouped by the requested k-NN mode.
pub struct QueryCounts {
    /// Queries that supplied `k`.
    pub top_k: Snapshot,
    /// Radial queries that supplied `min_score`.
    pub min_score: Snapshot,
    /// Radial queries that supplied `max_distance`.
    pub max_distance: Snapshot,
}

impl Counters {
    /// Counts one `knn` node run.
    pub fn record(&self, with_filter: bool) {
        self.queries.fetch_add(1, Ordering::Relaxed);
        if with_filter {
            self.filtered.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The counts now.
    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            queries: self.queries.load(Ordering::Relaxed),
            filtered: self.filtered.load(Ordering::Relaxed),
        }
    }
}

static PROCESS: [Counters; 3] = [const {
    Counters {
        queries: AtomicU64::new(0),
        filtered: AtomicU64::new(0),
    }
}; 3];

/// Counts one `knn` node run in this process.
pub(crate) fn record(mode: Mode, with_filter: bool) {
    PROCESS[mode_slot(mode)].record(with_filter);
    #[cfg(test)]
    THREAD.with(|n| n.set(n.get().saturating_add(1)));
}

fn mode_slot(mode: Mode) -> usize {
    match mode {
        Mode::TopK(_) => 0,
        Mode::MinScore(_) => 1,
        Mode::MaxDistance(_) => 2,
    }
}

#[cfg(test)]
thread_local! {
    static THREAD: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The `knn` nodes this thread has run, for a test that must not count
/// another test's.
#[cfg(test)]
pub(crate) fn thread_queries() -> u64 {
    THREAD.with(std::cell::Cell::get)
}

/// This process's counts.
pub fn snapshot() -> Snapshot {
    let QueryCounts {
        top_k,
        min_score,
        max_distance,
    } = by_mode();
    Snapshot {
        queries: top_k
            .queries
            .saturating_add(min_score.queries)
            .saturating_add(max_distance.queries),
        filtered: top_k
            .filtered
            .saturating_add(min_score.filtered)
            .saturating_add(max_distance.filtered),
    }
}

/// Reads the separate counters the stats endpoint exposes.
pub fn by_mode() -> QueryCounts {
    let [top_k, min_score, max_distance] = PROCESS.each_ref().map(Counters::snapshot);
    QueryCounts {
        top_k,
        min_score,
        max_distance,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_filtered_query_counts_as_a_query_and_as_filtered() {
        let c = Counters::default();
        assert_eq!(
            c.snapshot(),
            Snapshot {
                queries: 0,
                filtered: 0
            }
        );
        c.record(false);
        c.record(true);
        c.record(true);
        assert_eq!(
            c.snapshot(),
            Snapshot {
                queries: 3,
                filtered: 2
            }
        );
    }

    #[test]
    fn query_modes_and_filter_counts_do_not_cross_buckets() {
        let counters: [Counters; 3] = Default::default();
        counters[mode_slot(Mode::TopK(3))].record(false);
        counters[mode_slot(Mode::MinScore(0.5))].record(true);
        counters[mode_slot(Mode::MinScore(0.5))].record(false);
        counters[mode_slot(Mode::MaxDistance(8.0))].record(true);
        assert_eq!(
            counters.each_ref().map(Counters::snapshot),
            [
                Snapshot {
                    queries: 1,
                    filtered: 0,
                },
                Snapshot {
                    queries: 2,
                    filtered: 1,
                },
                Snapshot {
                    queries: 1,
                    filtered: 1,
                },
            ]
        );
    }
}
