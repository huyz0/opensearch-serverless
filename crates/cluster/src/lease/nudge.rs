//! Asking the node to renew its lease at its next tick instead of its next
//! period (spec `docs/specs/lease-heartbeat` AC-5). A request is one flag:
//! it costs no request, and the renewal it brings is the one the node would
//! make anyway, earlier. A renewal that did not land for a cause a retry
//! can clear is noted too, so the node tries again before peers find its
//! lease two renewals behind (spec `docs/specs/zone-loss-takeover` Z14).

use std::sync::atomic::Ordering;

use oss_blob::BlobError;

use super::membership::Membership;
use crate::ClusterError;

/// Whether a renewal that failed with `error` can land when tried again:
/// the store was unavailable, slow or busy, or the register kept moving.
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
                    | BlobError::Stream(_)
            )
    )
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

    /// Whether a renewal landed after failing ones since the last call, and
    /// clears it: retries move a node's renewals off its refreshes, so the
    /// lease thread reads the fleet in the same tick to keep them together.
    pub fn take_refresh_request(&self) -> bool {
        self.refresh_soon.swap(false, Ordering::AcqRel)
    }

    /// Notes how a renewal ended: failing when it did not land (the expiry
    /// this node stamped is still `before`) for a retryable cause; not
    /// failing once one lands, even when what followed it failed.
    pub(super) fn note_renewal<T>(&self, renewed: &Result<T, ClusterError>, before: i64) {
        let failing = match renewed {
            Ok(_) => false,
            Err(error) => self.own_expires_at_millis() == before && retryable(error),
        };
        if self.renew_failing.swap(failing, Ordering::AcqRel) && !failing {
            self.refresh_soon.store(true, Ordering::Release);
        }
    }
}
