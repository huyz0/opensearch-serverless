//! Dead leases kept between refreshes: a node that cannot be a reaper of a
//! dead node reads that node's lease less often than every refresh.

use std::sync::Arc;

use oss_format::NodeLease;

use super::lock;
use super::membership::Membership;
use super::refresh::View;
use crate::error::ClusterError;
use crate::placement::murmur3;

/// Whether this node may be a reaper of the dead node named, given the live
/// view of the refresh in progress; a node that may be reads it every refresh.
pub type DeadReadPolicy = Arc<dyn Fn(&str, &[NodeLease]) -> bool + Send + Sync>;

/// A dead lease naming epochs as last read, and when it is read again.
pub(super) struct DeadHeld {
    pub(super) lease: NodeLease,
    pub(super) read_at: i64,
    next_at: i64,
}

impl DeadHeld {
    /// Holds `lease`, read at `now`, until half the time it has been dead,
    /// at most `ttl_millis`, less a share of up to a quarter that differs by
    /// (`own`, dead node) so a fleet does not read in the same refresh.
    pub(super) fn new(lease: NodeLease, now: i64, ttl_millis: i64, own: &str) -> Self {
        let dead_for = now.saturating_sub(lease.expires_at_millis).max(0);
        let base = (dead_for / 2).min(ttl_millis);
        let share = i64::from(murmur3(&[own, "/", &lease.node_id]).unsigned_abs() % 256);
        let wait = base.saturating_sub((base / 4).saturating_mul(share) / 255);
        Self {
            read_at: now,
            next_at: now.saturating_add(wait),
            lease,
        }
    }

    /// Whether it is time to read the lease again.
    pub(super) fn due(&self, now: i64) -> bool {
        now >= self.next_at
    }
}

impl Membership {
    /// Lets this node read a dead lease naming epochs less often than every
    /// refresh, except one `policy` says it may reap; `None`, the default,
    /// reads every one every refresh.
    pub fn set_dead_read_policy(&self, policy: Option<super::DeadReadPolicy>) {
        *lock(&self.dead_policy) = policy;
        lock(&self.view).dead_held.clear();
    }

    /// Files what a read of one member found, and holds or drops its dead copy.
    pub(super) fn settle(
        &self,
        view: &mut View,
        id: &str,
        read: Result<Member, ClusterError>,
        now: i64,
        holding: bool,
        found: &mut Found,
    ) {
        view.dead_held.remove(id);
        match read {
            Ok(Member::Live(lease)) => {
                let lease = *lease;
                // ALLOC: one entry a member, at most max_members.
                view.last_read.insert(id.to_owned(), lease.clone());
                found.live.push(lease);
            }
            Ok(Member::Prunable(generation)) => {
                view.last_read.remove(id);
                // ALLOC: as above.
                found.prunable.push((id.to_owned(), generation));
            }
            Ok(Member::Dead(lease)) => {
                view.last_read.remove(id);
                if holding {
                    let own = lock(&self.own_lease)
                        .as_ref()
                        .map(|l| l.node_id.clone())
                        .unwrap_or_default();
                    let held = DeadHeld::new((*lease).clone(), now, self.config.ttl_millis, &own);
                    // ALLOC: one entry a dead member naming epochs, at most max_members.
                    view.dead_held.insert(id.to_owned(), held);
                }
                // ALLOC: as above.
                found.dead.push(*lease);
            }
            Ok(Member::Kept) | Err(_) => {
                view.last_read.remove(id);
            }
        }
    }
}

/// What one refresh has found so far.
#[derive(Default)]
pub(super) struct Found {
    pub(super) live: Vec<NodeLease>,
    pub(super) prunable: Vec<(String, u64)>,
    pub(super) dead: Vec<NodeLease>,
}

/// What a read of one listed member found.
pub(super) enum Member {
    Live(Box<NodeLease>),
    /// Claimed for pruning at this generation.
    Prunable(u64),
    /// Expired or revoked, naming write-log epochs: kept, and reported.
    Dead(Box<NodeLease>),
    /// Expired but kept, or not claimed.
    Kept,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lease(expires: i64) -> NodeLease {
        let mut l = NodeLease::new("n3", "e", "a", 0);
        l.expires_at_millis = expires;
        l
    }

    // AC-10: a lease whose expiry is ahead (early revoked) is due at once.
    #[test]
    fn a_lease_expiring_ahead_is_due_at_once() {
        let held = DeadHeld::new(lease(50_000), 10_000, 30_000, "n1");
        assert!(held.due(10_000));
    }

    #[test]
    fn the_wait_is_half_the_time_dead_at_most_a_lifetime_less_a_quarter_at_most() {
        let short = DeadHeld::new(lease(0), 20_000, 30_000, "n1");
        assert!(!short.due(27_499));
        assert!(short.due(30_000));
        let long = DeadHeld::new(lease(0), 1_000_000, 30_000, "n1");
        assert!(!long.due(1_022_499));
        assert!(long.due(1_030_000));
    }
}
