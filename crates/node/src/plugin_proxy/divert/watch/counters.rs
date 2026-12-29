//! What the health check has done on this route node, shown in
//! `_nodes/stats` as `serverless_unlisted`: counts since the node started,
//! so a monitor can tell an owner that checks from one that does not, and
//! see what the checks cost.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};

/// The check's counters on one node.
#[derive(Debug, Default)]
pub(crate) struct Counters {
    /// Whether the node owned the check at its last tick.
    pub owning: AtomicBool,
    /// Checks started.
    pub checks: AtomicU64,
    /// Checks that could not finish: the register, the stock cluster or a
    /// record could not be read.
    pub failed: AtomicU64,
    /// Requests sent to the stock cluster.
    pub stock_requests: AtomicU64,
    /// Catalog and release-record reads made by checks that finished.
    pub record_reads: AtomicU64,
    /// Reads of the health register: by the check, and by `_cluster/health`
    /// on any node.
    pub register_reads: AtomicU64,
    /// Writes of the health register tried, a refused conditional one too.
    pub register_writes: AtomicU64,
    /// When the last check started, in epoch milliseconds on this node's
    /// wall clock; 0 before one.
    pub last_check_millis: AtomicI64,
}

/// Adds one to `counter`.
pub(crate) fn bump(counter: &AtomicU64) {
    counter.fetch_add(1, Ordering::Relaxed);
}

impl Counters {
    /// The section's object.
    pub(crate) fn json(&self) -> String {
        let n = |c: &AtomicU64| c.load(Ordering::Relaxed);
        // ALLOC: one short object a stats call.
        format!(
            "{{\"owning\":{},\"checks\":{},\"failed\":{},\"stock_requests\":{},\
             \"record_reads\":{},\"register_reads\":{},\"register_writes\":{},\
             \"last_check_millis\":{}}}",
            self.owning.load(Ordering::Relaxed),
            n(&self.checks),
            n(&self.failed),
            n(&self.stock_requests),
            n(&self.record_reads),
            n(&self.register_reads),
            n(&self.register_writes),
            self.last_check_millis.load(Ordering::Relaxed),
        )
    }
}
