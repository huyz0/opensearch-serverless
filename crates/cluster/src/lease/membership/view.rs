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

    /// Marks the lease of `node_id`'s process `ephemeral_id` revoked in the
    /// held snapshot, as a revoke this node just recorded in the store left
    /// it; a store refresh reads the same. No request. A peer's view
    /// adopted before this node's next store refresh may still name the
    /// lease live, as every view did before the verdict, and so may a store
    /// refresh that read the lease before the revoke and lands after this.
    pub(in crate::lease) fn note_revoked(&self, node_id: &str, ephemeral_id: &str) {
        self.forget_held_copy(ephemeral_id);
        let mut seen = lock(&self.observed);
        if !seen
            .iter()
            .any(|l| l.node_id == node_id && l.ephemeral_id == ephemeral_id && !l.revoked)
        {
            return;
        }
        *seen = seen
            .iter()
            .map(|l| {
                let mut l = l.clone();
                // One lease a node: the check above found it of this process.
                if l.node_id == node_id {
                    l.revoked = true;
                }
                l
            })
            .collect(); // ALLOC: the members once, a verdict this node recorded.
    }

    /// Forgets the copy of process `ephemeral_id`'s lease that the next
    /// refresh would otherwise keep without reading, as after a verdict on
    /// it: a node left on the index (its lease names log epochs) is then
    /// read again, one GET, and reported dead rather than live from the
    /// copy held. No request.
    pub fn forget_held_copy(&self, ephemeral_id: &str) {
        let now = self.clock.now_millis();
        let mut view = lock(&self.view);
        view.peer_views_from = view.peer_views_from.max(now);
        let held: Vec<String> = view
            .last_read
            .iter()
            .filter(|(_, l)| l.ephemeral_id == ephemeral_id)
            .map(|(id, _)| id.clone())
            .collect(); // ALLOC: the ids of one process, one at most.
        for id in held {
            view.last_read.remove(&id);
            view.dead_held.remove(&id);
        }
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
