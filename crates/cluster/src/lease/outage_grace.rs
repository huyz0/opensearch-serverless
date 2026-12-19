//! A wait before taking over after an outage of the lease store.
//!
//! With the leases on the state group, a quorum loss longer than a lease
//! lifetime lets every lease run out: when the group answers again, every
//! node would find every other node dead and take its shards. With the
//! grace on, a node whose own renewal lands after its lease lapsed (or its
//! first renewal) refuses to revoke another node's lease for one lifetime
//! after, so the others renew first and only nodes that stay silent are
//! taken over.

use std::sync::atomic::Ordering;

use super::membership::Membership;

/// The value of the grace mark while the grace is off.
const OFF: i64 = i64::MIN;

impl Membership {
    /// Turns the wait on or off (off unless set).
    pub fn set_outage_grace(&self, on: bool) {
        self.outage_grace
            .store(if on { 0 } else { OFF }, Ordering::Release);
    }

    /// Whether this node withholds revocations at `now_millis`.
    pub fn in_outage_grace(&self, now_millis: i64) -> bool {
        let until = self.outage_grace.load(Ordering::Acquire);
        until != OFF && now_millis < until
    }

    /// Whether this node withholds revocations now, by its clock.
    pub fn in_outage_grace_now(&self) -> bool {
        self.in_outage_grace(self.clock.now_millis())
    }

    /// Notes a renewal that landed at `now_millis` while the expiry this
    /// node had stamped before it was `before` (0 before the first): one
    /// landing after a lapse starts the grace.
    pub(super) fn note_return(&self, before: i64, now_millis: i64) {
        if self.outage_grace.load(Ordering::Acquire) == OFF {
            return;
        }
        // A first renewal (`before` 0) counts as one after a lapse.
        if now_millis >= before.saturating_sub(self.skew_margin_millis()) {
            let until = now_millis.saturating_add(self.config.ttl_millis);
            self.outage_grace.store(until, Ordering::Release);
        }
    }
}
