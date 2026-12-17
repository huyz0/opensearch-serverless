//! The lease digest written twice a renewal period in a large fleet.
//!
//! Each node renews every third of a lifetime at its own phase, and the
//! digest writer reads every lease once a third of a lifetime. A lease its
//! owner renewed just after the writer read it sits in the digest nearly a
//! period old, so every reader whose phase falls later finds that copy under
//! half a lifetime and reads the lease itself: reads that grow with the
//! square of the fleet. Written every sixth of a lifetime instead, a digest
//! copy is never more than about half a period older than its owner's last
//! renewal, and readers stop reading leases one by one. The writer then reads
//! again only the leases whose owner is due to have renewed since its copy,
//! so its own lease reads stay one a lease a period; the cost is one digest
//! write (and its generation read) more a period, a constant in the fleet's
//! size, paid only from [`DIGEST_FAST_MIN_MEMBERS`] live members up.

use std::sync::atomic::Ordering;

#[cfg(doc)]
use super::early_revoke::DIGEST_FAST_MIN_MEMBERS;
use super::lock;
use super::membership::Membership;
use oss_format::{NodeLease, java_order};

impl Membership {
    /// Writes the digest twice a renewal period from `members` live members
    /// up; 0 never.
    pub fn set_digest_fast_min_members(&self, members: usize) {
        self.digest_fast_min.store(members, Ordering::Relaxed);
    }

    /// From how many live members the digest goes twice a period; 0 never.
    pub fn digest_fast_min_members(&self) -> usize {
        self.digest_fast_min.load(Ordering::Relaxed)
    }

    /// Whether the digest goes at the fast pace: the fleet as last observed
    /// has at least the members set.
    pub(super) fn digest_fast(&self) -> bool {
        let min = self.digest_fast_min.load(Ordering::Relaxed);
        min > 0 && lock(&self.observed).len() >= min
    }

    /// How long the digest writer waits between writes.
    pub(super) fn digest_every(&self, fast: bool) -> i64 {
        let ttl = self.config.ttl_millis;
        if fast { ttl / 6 } else { ttl / 3 }
    }

    /// Whether this node is the digest writer at the fast pace and its next
    /// write is due: a refresh then writes the digest even when the node's
    /// own refresh period has not come round. No request.
    pub fn digest_due(&self) -> bool {
        if !self.digest_fast() {
            return false;
        }
        let view = lock(&self.view);
        self.writes_digest(&view, self.clock.now_millis(), None)
    }

    /// Whether the digest writer, at the fast pace, keeps `held` rather than
    /// read the lease again: another node's live, unrevoked copy whose owner
    /// is not yet due to have renewed since: its renewal and a third of the
    /// lifetime it stamped. A copy read just before its owner renews is read
    /// again at the next write; leaning either way by the skew margin cost
    /// more reads on the simulated fleets (docs/specs/digest-pace).
    pub(super) fn digest_keeps(&self, held: &NodeLease, own: Option<&str>, now: i64) -> bool {
        let ttl = self.config.ttl_millis;
        let lifetime = held.lifetime_millis.unwrap_or(ttl);
        let due = held.renewed_at_millis(ttl).saturating_add(lifetime / 3);
        own != Some(held.node_id.as_str()) && !held.revoked && !held.is_expired_at(now) && now < due
    }

    /// The node most likely writing the digest as this node last observed
    /// the fleet: the first member by id whose copy is live now (neither
    /// revoked nor run out). A peer view asks it first: its copies are the
    /// freshest. Unlike the rule that decides whether this node writes it,
    /// which counts a member for a lifetime after its copy ran out, a
    /// member whose copy ran out is skipped: it is likely gone, and asking
    /// it would spend a pull's deadline. No request.
    #[must_use]
    pub fn digest_writer(&self) -> Option<String> {
        let now = self.clock.now_millis();
        lock(&self.observed)
            .iter()
            .filter(|m| !m.is_expired_at(now))
            .min_by(|a, b| java_order(&a.node_id, &b.node_id))
            // ALLOC: one node id a refresh.
            .map(|m| m.node_id.clone())
    }
}
