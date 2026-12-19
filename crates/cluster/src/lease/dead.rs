//! Finishing a verdict that a node is dead (spec `docs/specs/lease-heartbeat`).
//!
//! The lease is the evidence, so it is revoked first, even while it has not
//! expired, and only then is the node taken off the members index, unless
//! its lease names log epochs: such a node stays listed, as the refresh
//! keeps every dead writer, for the reapers to find its log. A crash
//! between the two leaves a revoked lease, and the next call with the same
//! process finishes the index. The reverse order would leave an index entry
//! gone with the lease still live and nothing to show why.
//!
//! The caller has already agreed, with other watchers and indirect probes,
//! that the node is dead; this only writes it down, and a renewal that lands
//! first still wins, so a live node is never revoked over its own renewal.

use oss_blob::SwapOutcome;
use oss_format::MAX_LEASE_BYTES;

use super::REVOKE_ATTEMPTS;
use super::membership::{Membership, index_bytes};
use crate::error::ClusterError;

/// What [`Membership::revoke_dead`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeadOutcome {
    /// The lease was revoked here and the node is off the index (still on
    /// it when the lease names log epochs).
    Revoked,
    /// The lease was already revoked; the index is now finished (left as
    /// it is when the lease names log epochs).
    Finished,
    /// The lease is gone; the node is off the index.
    Absent,
    /// The lease belongs to a later process of that node: nothing changed.
    Superseded,
    /// The node renewed while the verdict ran: nothing changed.
    Renewed,
    /// The store failed or kept losing the swap: whatever was written
    /// stays, and the verdict can be finished by anyone who reads it.
    Failed,
    /// [`Membership::revoke_missed`] only: the lease has not missed two
    /// renewals yet, so nothing changed.
    NotMissed,
    /// Its `admit` said no ([`Membership::revoke_missed`]), or this node
    /// is back from an outage and gives the others a lifetime to renew
    /// ([`Membership::set_outage_grace`]): nothing changed.
    Withheld,
}

impl Membership {
    /// Records that process `ephemeral_id` of `node_id` is dead: its lease
    /// swapped to a revoked copy at the generation read (an unexpired lease
    /// too), then the node removed from the members index unless its lease
    /// names log epochs (the reapers find a dead node's log through the
    /// index). Two reads and two swaps, one of each with epochs; each
    /// repeats a lost swap at most `REVOKE_ATTEMPTS` times.
    pub fn revoke_dead(&self, node_id: &str, ephemeral_id: &str) -> DeadOutcome {
        self.revoke_with(node_id, ephemeral_id, None)
    }

    /// [`Membership::revoke_dead`] for every verdict outside the anchor
    /// stamp: the lease it reads is also its witness, so it refuses with
    /// [`DeadOutcome::NotMissed`] unless the lease says it answers
    /// heartbeats (its node then stops holding it good before this mark) and
    /// has missed two renewals by now ([`Membership::missed_renewal`]). Once the first read shows that,
    /// and before any write, it asks `admit` (to take a verdict slot), and
    /// gives [`DeadOutcome::Withheld`] when that says no. No request beyond
    /// [`Membership::revoke_dead`]'s.
    pub fn revoke_missed(
        &self,
        node_id: &str,
        ephemeral_id: &str,
        admit: &mut dyn FnMut() -> bool,
    ) -> DeadOutcome {
        self.revoke_with(node_id, ephemeral_id, Some(admit))
    }

    /// Whether `lease` has missed two renewals by now on this node's clock:
    /// now is past its last renewal plus two thirds of the lifetime it was
    /// stamped for (it renews every third) plus the skew margin. One missed
    /// renewal is not enough: a healthy node renews on a tick that runs late
    /// by the work of the ticks before it, and a renewal that did not land
    /// is tried again at the next tick, once a quarter of the period has
    /// passed ([`Membership::renewal_failing`]). A lease that does not say its lifetime (an older build)
    /// is never judged missed: its writer's lease time is unknown here.
    pub fn missed_renewal(&self, lease: &oss_format::NodeLease) -> bool {
        let Some(lifetime) = lease.lifetime_millis else {
            return false;
        };
        let due = lease
            .expires_at_millis
            .saturating_sub(lifetime)
            .saturating_add(lifetime.saturating_mul(2) / 3)
            .saturating_add(self.skew_margin_millis());
        self.clock.now_millis() > due
    }

    fn revoke_with(
        &self,
        node_id: &str,
        ephemeral_id: &str,
        mut admit: Option<&mut dyn FnMut() -> bool>,
    ) -> DeadOutcome {
        // Back from an outage, the others get one lifetime to renew first.
        if self.in_outage_grace(self.clock.now_millis()) {
            return DeadOutcome::Withheld;
        }
        let Ok(key) = self.lease_key(node_id) else {
            return DeadOutcome::Failed;
        };
        // ALLOC: two lease buffers a verdict, MAX_LEASE_BYTES each.
        let (mut read, mut write) = (vec![0u8; MAX_LEASE_BYTES], vec![0u8; MAX_LEASE_BYTES]);
        let mut first_seen_expiry = None;
        let mut revoked_here = false;
        let mut was_absent = false;
        let mut decided = false;
        // A lease naming log epochs stays listed: the dead-log pass and the
        // proactive takeover find a dead node's log through the index only.
        let mut names_epochs = false;
        for _ in 0..REVOKE_ATTEMPTS {
            let Ok(found) = self.read_lease(&key, &mut read, super::LeaseRead::Revoke) else {
                return DeadOutcome::Failed;
            };
            let Some((generation, lease)) = found else {
                was_absent = true;
                decided = true;
                break;
            };
            if lease.ephemeral_id != ephemeral_id {
                return DeadOutcome::Superseded;
            }
            if lease.revoked {
                names_epochs = lease.names_epochs();
                decided = true;
                break;
            }
            if first_seen_expiry.is_some_and(|seen| seen != lease.expires_at_millis) {
                return DeadOutcome::Renewed;
            }
            if let Some(admit) = admit.as_mut() {
                // Only a lease that says it answers heartbeats stops being
                // held good by its node at this mark (`self_valid_at`).
                if !super::heartbeat::answers_heartbeats(&lease) || !self.missed_renewal(&lease) {
                    return DeadOutcome::NotMissed;
                }
                if first_seen_expiry.is_none() && !admit() {
                    return DeadOutcome::Withheld;
                }
            }
            first_seen_expiry = Some(lease.expires_at_millis);
            names_epochs = lease.names_epochs();
            let mut revoked = lease;
            revoked.revoked = true;
            let Ok(len) = revoked.write(&mut write) else {
                return DeadOutcome::Failed;
            };
            let value = write.get(..len).unwrap_or_default();
            match self.store.swap(&key, generation, value) {
                Ok(SwapOutcome::Applied(_)) => {
                    revoked_here = true;
                    decided = true;
                    break;
                }
                Ok(SwapOutcome::Conflict(_)) => {}
                Err(_) => return DeadOutcome::Failed,
            }
        }
        if !decided || (!names_epochs && self.drop_from_index(node_id).is_err()) {
            return DeadOutcome::Failed;
        }
        // This node's own view takes the revoke at once rather than at its
        // next refresh: its forwards to that process give up, and its next
        // write for the process's shards goes to the takeover.
        self.note_revoked(node_id, ephemeral_id);
        if was_absent {
            DeadOutcome::Absent
        } else if revoked_here {
            DeadOutcome::Revoked
        } else {
            DeadOutcome::Finished
        }
    }

    /// Takes `node_id` off the members index: a read, and a swap when it is
    /// listed.
    fn drop_from_index(&self, node_id: &str) -> Result<(), ClusterError> {
        // ALLOC: one index buffer a verdict, at most max_members ids.
        let mut buf = vec![0u8; index_bytes(self.config.max_members)];
        for _ in 0..REVOKE_ATTEMPTS {
            let Some((generation, mut ids)) = self.read_index(&mut buf)? else {
                return Ok(());
            };
            if !ids.iter().any(|id| id == node_id) {
                return Ok(());
            }
            ids.retain(|id| id != node_id);
            if let SwapOutcome::Applied(_) = self.write_index(&ids, generation, &mut buf)? {
                return Ok(());
            }
        }
        Err(ClusterError::Contended)
    }
}
