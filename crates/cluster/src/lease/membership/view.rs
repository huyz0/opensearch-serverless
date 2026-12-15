//! A held membership snapshot with the optional local lease.

use super::{Arc, Membership, NodeLease, lock};

impl Membership {
    /// Capacity shared by the lease index and peer discovery.
    pub fn max_members(&self) -> usize {
        self.config.max_members
    }

    /// The members as last refreshed, and this node itself while its own
    /// lease is unexpired, even before a refresh has seen it.
    pub fn current(&self) -> Arc<[NodeLease]> {
        self.with_current(|seen, own| match own {
            Some(own) => {
                // ALLOC: the members and this node, once a call that adds it.
                seen.iter().cloned().chain([own.clone()]).collect()
            }
            None => seen,
        })
    }

    /// Reads the observed snapshot and any live local lease absent from it.
    ///
    /// The reader runs under the local lease lock. It must do bounded work
    /// without I/O or calls back into membership.
    pub fn with_current<R>(
        &self,
        read: impl FnOnce(Arc<[NodeLease]>, Option<&NodeLease>) -> R,
    ) -> R {
        let seen = Arc::clone(&lock(&self.observed));
        let own = lock(&self.own_lease);
        let missing = own.as_ref().filter(|own| {
            !own.is_expired_at(self.clock.now_millis())
                && !seen.iter().any(|lease| lease.node_id == own.node_id)
        });
        read(seen, missing)
    }
}
