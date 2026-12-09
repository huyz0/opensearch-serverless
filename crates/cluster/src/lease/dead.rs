//! Finishing a verdict that a node is dead (spec `docs/specs/lease-heartbeat`).
//!
//! The lease is the evidence, so it is revoked first, even while it has not
//! expired, and only then is the node taken off the members index. A crash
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
    /// The lease was revoked here and the node is off the index.
    Revoked,
    /// The lease was already revoked; the index is now finished.
    Finished,
    /// The lease is gone; the node is off the index.
    Absent,
    /// The lease belongs to a later process of that node: nothing changed.
    Superseded,
    /// The node renewed while the verdict ran: nothing changed.
    Renewed,
    /// The lease is revoked but the node could not be taken off the index:
    /// the verdict stands, and the call is repeated until the index is
    /// finished (a revoked lease is no longer a suspect, so nothing else
    /// would).
    IndexPending,
    /// The store failed or kept losing the swap before the lease was
    /// decided: whatever was written stays.
    Failed,
}

impl Membership {
    /// Records that process `ephemeral_id` of `node_id` is dead: its lease
    /// swapped to a revoked copy at the generation read (an unexpired lease
    /// too), then the node removed from the members index. Two reads and
    /// two swaps; each repeats a lost swap at most `REVOKE_ATTEMPTS` times.
    pub fn revoke_dead(&self, node_id: &str, ephemeral_id: &str) -> DeadOutcome {
        let Ok(key) = self.lease_key(node_id) else {
            return DeadOutcome::Failed;
        };
        // ALLOC: two lease buffers a verdict, MAX_LEASE_BYTES each.
        let (mut read, mut write) = (vec![0u8; MAX_LEASE_BYTES], vec![0u8; MAX_LEASE_BYTES]);
        let mut first_seen_expiry = None;
        let mut revoked_here = false;
        let mut was_absent = false;
        let mut decided = false;
        for _ in 0..REVOKE_ATTEMPTS {
            let Ok(found) = self.read_lease(&key, &mut read) else {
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
                decided = true;
                break;
            }
            if first_seen_expiry.is_some_and(|seen| seen != lease.expires_at_millis) {
                return DeadOutcome::Renewed;
            }
            first_seen_expiry = Some(lease.expires_at_millis);
            let mut revoked = lease;
            revoked.revoked = true;
            let Ok(len) = revoked.write(&mut write) else {
                return DeadOutcome::Failed;
            };
            let value = write.get(..len).unwrap_or_default();
            match self.store.swap_register(&key, generation, value) {
                Ok(SwapOutcome::Applied(_)) => {
                    revoked_here = true;
                    decided = true;
                    break;
                }
                Ok(SwapOutcome::Conflict(_)) => {}
                Err(_) => return DeadOutcome::Failed,
            }
        }
        if !decided {
            return DeadOutcome::Failed;
        }
        if self.drop_from_index(node_id).is_err() {
            return DeadOutcome::IndexPending;
        }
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
