//! Asking the node to renew its lease at its next tick instead of its next
//! period (spec `docs/specs/lease-heartbeat` AC-5). A request is one flag:
//! it costs no request, and the renewal it brings is the one the node would
//! make anyway, earlier.

use std::sync::atomic::Ordering;

use super::membership::Membership;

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
