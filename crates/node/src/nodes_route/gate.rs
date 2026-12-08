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
    /// Searches that ran without a slot because the gate was full or its
    /// waiters were at the cap: the gate's overload signal.
    pub overflow: u64,
}

/// Reads the search gate's counters when called; none while no gate is
/// installed.
pub type SlotsReport = Arc<dyn Fn() -> Option<GateCounts> + Send + Sync>;

/// The search gate's counters as `thread_pool.search` draws them.
#[cfg(feature = "reader")]
pub(crate) fn gate_counts(r: &crate::search_slots::Report) -> GateCounts {
    let to = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    GateCounts {
        slots: to(r.slots),
        waiting: to(r.waiting),
        in_use: to(r.in_use),
        admitted: r.admitted,
        overflow: r.overflow_full.saturating_add(r.overflow_cap),
    }
}

#[cfg(all(test, feature = "reader"))]
mod tests {
    use super::gate_counts;
    use crate::search_slots::Report;

    #[test]
    fn each_gate_counter_lands_in_its_own_pool_field() {
        let r = Report {
            slots: 8,
            in_use: 3,
            waiting: 2,
            admitted: 41,
            overflow_full: 5,
            overflow_cap: 7,
            past_wait: 100,
            ..Report::default()
        };
        let c = gate_counts(&r);
        assert_eq!(
            (c.slots, c.in_use, c.waiting, c.admitted, c.overflow),
            (8, 3, 2, 41, 12)
        );
    }
}
