//! How long this node holds its own lease good, by its own clock and with
//! no request (spec `docs/specs/zone-loss-takeover` Z17). A node stops
//! acting as a holder before any peer may take over from it: a skew margin
//! before its expiry, and, while its lease says it answers heartbeats (so a
//! verdict may revoke it once it is two renewals behind), a skew margin
//! before the peers' two-renewals mark. A node that learnt its lease was
//! revoked holds it good again only once a renewal lands.

use std::sync::atomic::Ordering;

use super::membership::Membership;

impl Membership {
    /// Whether this node's own lease is still valid by its own clock, with
    /// no I/O: true before the first renewal; then false once it learnt
    /// the lease was revoked, until a renewal lands; else until its expiry
    /// less the skew margin, and, while the last renewal that landed said
    /// it answers heartbeats, until that renewal plus two thirds of its
    /// lifetime less the skew margin (peers judge it two renewals behind a
    /// skew margin after that mark, on their clocks).
    pub fn self_valid_at(&self, now_millis: i64) -> bool {
        let expiry = self.own_expires.load(Ordering::Acquire);
        if expiry == 0 {
            return true;
        }
        if self.revoked_seen.load(Ordering::Acquire) {
            return false;
        }
        let skew = self.skew_margin_millis();
        let mut end = expiry.saturating_sub(skew);
        let lifetime = self.stamped_millis.load(Ordering::Acquire);
        if self.fence_early.load(Ordering::Acquire) && lifetime > 0 {
            let missed_at = expiry
                .saturating_sub(lifetime)
                .saturating_add(lifetime.saturating_mul(2) / 3);
            end = end.min(missed_at.saturating_sub(skew));
        }
        now_millis < end
    }

    /// Whether this node once held a lease and no longer does, by its own
    /// clock and margin: the question to ask before renewing.
    pub fn self_lapsed_at(&self, now_millis: i64) -> bool {
        let expiry = self.own_expires.load(Ordering::Acquire);
        expiry != 0 && now_millis >= expiry.saturating_sub(self.skew_margin_millis())
    }

    /// Takes in a notice that a verdict revoked this process's lease: the
    /// node stops holding it good at once and renews at its next tick.
    pub fn heard_revoked(&self) {
        self.revoked_seen.store(true, Ordering::Release);
        self.request_renewal();
    }
}
