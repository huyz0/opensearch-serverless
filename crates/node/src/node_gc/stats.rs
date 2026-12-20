//! The per-node GC's counters, drawn into node stats.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// What the GC has done since start.
#[derive(Default)]
pub struct GcStats {
    /// Passes run.
    pub passes: AtomicU64,
    /// Stripes read.
    pub stripe_reads: AtomicU64,
    /// Stripe reads that failed.
    pub stripe_failures: AtomicU64,
    /// Indexes looked up.
    pub lookups: AtomicU64,
    /// Look-ups that failed.
    pub lookup_failures: AtomicU64,
    /// Passes that found a stripe's changes since its mark dropped.
    pub dropped: AtomicU64,
    /// Shards let go.
    pub released: AtomicU64,
    /// Shards of gone indexes kept because they were being answered.
    pub kept: AtomicU64,
    /// Held shards with no index name at the last pass.
    pub unnamed: AtomicU64,
    /// Record lines removed.
    pub lines_removed: AtomicU64,
    /// Record prunes that failed.
    pub prune_failures: AtomicU64,
}

impl GcStats {
    /// The `gc` part of the `serverless_copies` stats section, as JSON.
    #[must_use]
    pub fn json(&self) -> String {
        format!(
            "{{\"passes\":{},\"stripe_reads\":{},\"stripe_failures\":{},\"lookups\":{},\
             \"lookup_failures\":{},\"dropped\":{},\"released\":{},\"kept\":{},\"unnamed\":{},\
             \"lines_removed\":{},\"prune_failures\":{}}}",
            self.passes.load(Relaxed),
            self.stripe_reads.load(Relaxed),
            self.stripe_failures.load(Relaxed),
            self.lookups.load(Relaxed),
            self.lookup_failures.load(Relaxed),
            self.dropped.load(Relaxed),
            self.released.load(Relaxed),
            self.kept.load(Relaxed),
            self.unnamed.load(Relaxed),
            self.lines_removed.load(Relaxed),
            self.prune_failures.load(Relaxed),
        )
    }
}
