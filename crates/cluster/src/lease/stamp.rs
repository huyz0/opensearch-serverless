//! The lifetime a node stamps on its own lease (spec
//! `docs/specs/lease-heartbeat` AC-6 and AC-7). It is the lease time unless
//! the anchor is in force, when it is longer. Peers read the stamped expiry
//! from the lease itself, so a longer stamp needs nothing of them.

use std::sync::atomic::Ordering;

use oss_format::NodeLease;

use super::heartbeat::HEARTBEAT_ROLE;
use super::membership::Membership;

impl Membership {
    /// The lifetime the next renewal stamps: the lease time, or the longer
    /// one set by [`Membership::set_stamp_lifetime`].
    pub fn stamp_lifetime_millis(&self) -> i64 {
        match self.stamp_millis.load(Ordering::Acquire) {
            0 => self.config.ttl_millis,
            longer => longer,
        }
    }

    /// The lifetime the last renewal stamped (the lease time before the
    /// first): what a peer reads of this node's lease, and so the period the
    /// next renewal is due by, a third of it.
    pub fn stamped_lifetime_millis(&self) -> i64 {
        match self.stamped_millis.load(Ordering::Acquire) {
            0 => self.config.ttl_millis,
            written => written,
        }
    }

    /// Stamps `longer` milliseconds from the next renewal, or the lease time
    /// for `None` (and for a value that is not longer than it). Going back to
    /// a shorter stamp asks for a renewal at the next tick, since the lease
    /// in the store is stamped for the longer time; going longer waits for
    /// the next renewal.
    pub fn set_stamp_lifetime(&self, longer: Option<i64>) {
        let wanted = longer.filter(|m| *m > self.config.ttl_millis).unwrap_or(0);
        let before = self.stamp_millis.swap(wanted, Ordering::AcqRel);
        if wanted < before {
            self.request_renewal();
        }
    }

    /// Says in the lease this node writes whether it answers heartbeats: the
    /// role is added to what the caller renews when advertised, and is not
    /// when not (the caller's own lease never carries it). A peer counts the
    /// node a handler by it.
    pub fn set_heartbeat_advertised(&self, on: bool) {
        if self.advertise_heartbeat.swap(on, Ordering::AcqRel) != on {
            self.request_renewal();
        }
    }

    /// `lease` with the heartbeat role added when advertised.
    pub(super) fn with_handler_role(&self, mut lease: NodeLease) -> NodeLease {
        let has = lease.roles().iter().any(|r| r == HEARTBEAT_ROLE);
        if !has && self.advertise_heartbeat.load(Ordering::Acquire) {
            let mut roles = lease.roles().to_vec(); // ALLOC: a node's few roles, a renewal.
            roles.push(HEARTBEAT_ROLE.to_owned()); // ALLOC: one role.
            lease.set_roles(roles);
        }
        lease
    }
}
