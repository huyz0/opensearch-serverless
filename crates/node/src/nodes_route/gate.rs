//! What `thread_pool.search` of `_nodes/stats` draws from the search gate.

use std::sync::Arc;

/// The search gate's counters `thread_pool.search` draws.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GateCounts {
    /// The gate's slots.
    pub slots: u64,
    /// Searches waiting for one.
    pub waiting: u64,
    /// Slots held now.
    pub in_use: u64,
    /// Searches admitted since the start.
    pub admitted: u64,
}

/// Reads the search gate's counters when called; none while no gate is
/// installed.
pub type SlotsReport = Arc<dyn Fn() -> Option<GateCounts> + Send + Sync>;
