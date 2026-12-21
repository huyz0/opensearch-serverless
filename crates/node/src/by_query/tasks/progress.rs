//! What a running by-query task has done so far, written by its walk after
//! each document and read by `GET /_tasks/{id}` (core's
//! `BulkByScrollTask.Status`).

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};

use oss_coordinator::docs::by_query::Walk;

/// The walk's counts, one writer (the task's thread) and any number of
/// readers. The fields are read one at a time, so a poll of a running task
/// may mix two documents' counts; a finished task's are consistent.
#[derive(Debug, Default)]
pub(in crate::by_query) struct Progress {
    pub(in crate::by_query) pace: crate::by_query::pace::Pace,
    visited: AtomicU64,
    updated: AtomicU64,
    created: AtomicU64,
    deleted: AtomicU64,
    noops: AtomicU64,
    conflicts: AtomicU64,
    batches: AtomicU64,
}

impl Progress {
    /// Records the counts of `walk` and how its changes split into
    /// `(updated, created, deleted)`.
    pub(in crate::by_query) fn set(
        &self,
        walk: &Walk,
        (updated, created, deleted): (u64, u64, u64),
    ) {
        self.visited.store(walk.visited, Ordering::Relaxed);
        self.updated.store(updated, Ordering::Relaxed);
        self.created.store(created, Ordering::Relaxed);
        self.deleted.store(deleted, Ordering::Relaxed);
        self.noops.store(walk.noops, Ordering::Relaxed);
        self.conflicts.store(walk.conflicts, Ordering::Relaxed);
        self.batches
            .store(u64::from(walk.batches), Ordering::Relaxed);
    }

    /// The status object. `total` is the documents visited so far: the walk
    /// runs without counting first, which would search every shard. The
    /// changed documents are split as the change counts them; `canceled` reads "by user request" once a cancel was asked for.
    pub(in crate::by_query) fn status_json(&self, cancelled: bool) -> String {
        let (updated, created, deleted) = (
            self.updated.load(Ordering::Relaxed),
            self.created.load(Ordering::Relaxed),
            self.deleted.load(Ordering::Relaxed),
        );
        // ALLOC: one small body a read.
        let mut out = String::new();
        let _ = write!(
            out,
            r#"{{"total":{},"updated":{updated},"created":{created},"deleted":{deleted},"batches":{},"version_conflicts":{},"noops":{},"retries":{{"bulk":0,"search":0}},"#,
            self.visited.load(Ordering::Relaxed),
            self.batches.load(Ordering::Relaxed),
            self.conflicts.load(Ordering::Relaxed),
            self.noops.load(Ordering::Relaxed),
        );
        if cancelled {
            out.push_str(r#""canceled":"by user request","#);
        }
        out.push_str(&self.pace.fields());
        out.push('}');
        out
    }
}
