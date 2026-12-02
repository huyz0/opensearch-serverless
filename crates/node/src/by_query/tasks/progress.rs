//! What a running by-query task has done so far, written by its walk after
//! each document and read by `GET /_tasks/{id}` (core's
//! `BulkByScrollTask.Status`).

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};

use oss_coordinator::docs::by_query::Walk;

/// The walk's counts, one writer (the task's thread) and any number of readers.
#[derive(Debug, Default)]
pub(in crate::by_query) struct Progress {
    visited: AtomicU64,
    changed: AtomicU64,
    noops: AtomicU64,
    conflicts: AtomicU64,
    batches: AtomicU64,
}

impl Progress {
    /// Records the counts of `walk`.
    pub(in crate::by_query) fn set(&self, walk: &Walk) {
        self.visited.store(walk.visited, Ordering::Relaxed);
        self.changed.store(walk.changed, Ordering::Relaxed);
        self.noops.store(walk.noops, Ordering::Relaxed);
        self.conflicts.store(walk.conflicts, Ordering::Relaxed);
        self.batches
            .store(u64::from(walk.batches), Ordering::Relaxed);
    }

    /// The status object. `total` is the documents visited so far: the walk
    /// runs without counting first, which would search every shard. The
    /// changed documents are `deleted`, `updated` or `created` by the
    /// action; `canceled` reads "by user request" once a cancel was asked for.
    pub(in crate::by_query) fn status_json(&self, action: &str, cancelled: bool) -> String {
        let changed = self.changed.load(Ordering::Relaxed);
        let (updated, created, deleted) =
            if action.ends_with("/byquery") && action.contains("update") {
                (changed, 0, 0)
            } else if action.ends_with("/reindex") {
                (0, changed, 0)
            } else {
                (0, 0, changed)
            };
        // ALLOC: one small body a read.
        let mut out = String::new();
        let _ = write!(
            out,
            r#"{{"total":{},"updated":{updated},"created":{created},"deleted":{deleted},"batches":{},"version_conflicts":{},"noops":{},"retries":{{"bulk":0,"search":0}},"throttled_millis":0,"requests_per_second":-1.0,"#,
            self.visited.load(Ordering::Relaxed),
            self.batches.load(Ordering::Relaxed),
            self.conflicts.load(Ordering::Relaxed),
            self.noops.load(Ordering::Relaxed),
        );
        if cancelled {
            out.push_str(r#""canceled":"by user request","#);
        }
        out.push_str(r#""throttled_until_millis":0}"#);
        out
    }
}
