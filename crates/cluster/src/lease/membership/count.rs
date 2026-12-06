//! Counts live node leases from the cached membership view.

use std::sync::Arc;

use super::{Membership, lock};

impl Membership {
    /// Counts live cached leases and this node's own lease without copying
    /// lease data or reading storage. A live local lease counts once.
    pub fn live_count_at(&self, now: i64) -> usize {
        let seen = Arc::clone(&lock(&self.observed));
        let own = lock(&self.own_lease);
        let live = || seen.iter().filter(|lease| !lease.is_expired_at(now));
        let own_extra = own.as_ref().is_some_and(|own| {
            !own.is_expired_at(now) && !live().any(|lease| lease.node_id == own.node_id)
        });
        live().count().saturating_add(usize::from(own_extra))
    }
}
