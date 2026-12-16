//! Asking the node to renew its lease at its next tick instead of its next
//! period (spec `docs/specs/lease-heartbeat` AC-5). A request is one flag:
//! it costs no request, and the renewal it brings is the one the node would
//! make anyway, earlier. A renewal that did not land for a cause a retry
//! can clear is noted too, so the node tries again well before its lease
//! runs out (spec `docs/specs/renewal-retry`). Callers renew one at a time
//! (the lease keeper serializes them): the note compares the expiry before
//! and after a renewal.

use std::sync::atomic::Ordering;

use oss_blob::BlobError;
use oss_format::NodeLease;

use super::membership::Membership;
use crate::ClusterError;

/// Whether a renewal that failed with `error` can land when tried again:
/// the store was unavailable, slow or busy, or the register kept moving.
/// A stream error is the caller's own buffer bound and fails again.
/// A refused, malformed or duplicate lease fails the same way again, and a
/// revoked one asks for its own renewal.
fn retryable(error: &ClusterError) -> bool {
    matches!(
        error,
        ClusterError::Contended
            | ClusterError::Blob(
                BlobError::Throttled
                    | BlobError::Unavailable
                    | BlobError::Conflict
                    | BlobError::Busy
            )
    )
}

impl Membership {
    /// Writes or renews this node's lease, stamping its expiry at
    /// `now + ttl`, and returns the lease as written. A swap from the
    /// generation this node last wrote: one request once enrolled.
    ///
    /// This does not check whether the lease had lapsed: a node whose lease
    /// lapsed has lost every shard it held, and must let go of them before
    /// it renews ([`Membership::self_lapsed_at`] is the question to ask
    /// first).
    ///
    /// # Errors
    ///
    /// [`ClusterError::Revoked`] when a successor revoked this process's
    /// lease, which is not written over: the next renewal starts afresh.
    /// [`ClusterError::Duplicate`] when another live process at another
    /// address holds the id. [`ClusterError::Contended`] when the register
    /// moved again under the retry. [`ClusterError::Blob`] when the store
    /// fails, and [`ClusterError::Format`] for a lease or index that does
    /// not fit its bound.
    pub fn renew(&self, lease: &NodeLease) -> Result<NodeLease, ClusterError> {
        let before = self.own_expires_at_millis();
        let renewed = self.renew_once(lease);
        self.note_renewal(&renewed, before);
        renewed
    }
}

impl Membership {
    /// Asks for a renewal at the next tick: a node was told its lease was
    /// revoked, or found it so.
    pub fn request_renewal(&self) {
        self.renew_soon.store(true, Ordering::Release);
    }

    /// Whether a renewal was asked for since the last call, and clears the
    /// ask.
    pub fn take_renewal_request(&self) -> bool {
        self.renew_soon.swap(false, Ordering::AcqRel)
    }

    /// Whether this node's last renewal did not land for a cause a retry
    /// can clear: the lease thread then tries again sooner than its period.
    #[must_use]
    pub fn renewal_failing(&self) -> bool {
        self.renew_failing.load(Ordering::Acquire)
    }

    /// Notes how a renewal ended: failing when it did not land (the expiry
    /// this node stamped is still `before`) for a retryable cause; not
    /// failing once one lands, even when what followed it failed.
    pub(super) fn note_renewal<T>(&self, renewed: &Result<T, ClusterError>, before: i64) {
        let failing = match renewed {
            Ok(_) => false,
            Err(error) => self.own_expires_at_millis() == before && retryable(error),
        };
        self.renew_failing.store(failing, Ordering::Release);
    }
}

impl Membership {
    /// Asks for a fleet refresh at the next tick: a peer said a verdict
    /// declared a node dead, so the view that still lists it is out of date.
    /// One flag, no request; the refresh it brings is the one the node would
    /// make at its next period, earlier.
    pub fn request_refresh(&self) {
        self.refresh_soon.store(true, Ordering::Release);
    }

    /// Whether a refresh was asked for since the last call, and clears the
    /// ask.
    pub fn take_refresh_request(&self) -> bool {
        self.refresh_soon.swap(false, Ordering::AcqRel)
    }
}

impl Membership {
    /// Whether a renewal found this process's lease revoked since the last
    /// call, and clears the mark: the node must let go of every shard it
    /// held, since a peer may hold them by now.
    pub fn take_revoked(&self) -> bool {
        self.revoked_seen.swap(false, Ordering::AcqRel)
    }
}

/// Whether `stored`, read from this node's lease register after a renewal
/// conflicted, is this very process's own live, unrevoked lease: a renewal
/// of ours that landed after its answer was lost. Every peer that takes a
/// node's shards over first swaps its lease to a revoked copy at the
/// generation it read, or finds the register absent; a revoked copy is
/// caught before this, and an absent register (or another process's lease,
/// or a lapse since this process's last answered renewal, which
/// `Membership::self_lapsed_at` flags) still marks the node. So with this
/// copy in place no peer can hold the shards, and the node keeps them.
pub(super) fn own_copy<E>(stored: &Result<NodeLease, E>, lease: &NodeLease, now: i64) -> bool {
    matches!(stored, Ok(stored) if stored.ephemeral_id == lease.ephemeral_id
        && !stored.revoked
        && stored.expires_at_millis > now)
}
