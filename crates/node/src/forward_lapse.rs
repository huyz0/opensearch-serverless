//! When a forward gives up on its owner (docs/specs/zone-loss-takeover Z5):
//! a bulk is not sent to an owner whose lease ran out by this node's clock,
//! and a forward that is waiting for its answer ends, with the timeout's
//! 503, once this node's lease view says the owner's process is gone. Both
//! read only the leases the node already holds: no request.
//!
//! An owner that stopped answering with its sockets open (a zone that lost
//! power) would otherwise hold each forward for the whole forward timeout,
//! and the client's next try would go to it again until the view drops it.
//!
//! The margin is a 32nd of the lease's stated lifetime, the cluster's
//! default skew margin, whatever a node's own margin is set to. A node whose
//! own lease view stops refreshing for longer than a renewal period and
//! the margin reads a live owner as lapsed: its bulks then go to the
//! takeover's head read, which finds the lease renewed (at most the hold's
//! three head reads), and the conditional writes keep it correct.

use std::sync::atomic::{AtomicBool, Ordering};

use oss_format::NodeLease;
use oss_types::settings::{BoolSetting, Scope, Setting, Source};

use crate::push_link::Leases;

/// `serverless.write.forward_give_up_on_lease_loss`: whether a forward to a
/// shard owner gives up once this node's lease view says the owner's
/// process is gone (revoked, replaced, or run out by more than the skew
/// margin), instead of waiting out the forward timeout.
pub const GIVE_UP_ON_LEASE_LOSS: BoolSetting = BoolSetting::new(
    "serverless.write.forward_give_up_on_lease_loss",
    true,
    Scope::Node,
    "Stop waiting on a forwarded write, and send none, once this node's lease view says the owner's process is gone.",
)
.dynamic();

/// The settings this module reads.
pub static SETTINGS: &[&Setting] = &[GIVE_UP_ON_LEASE_LOSS.setting()];

/// The share of a lease's lifetime a reader allows for clocks apart: the
/// cluster's skew margin, a 32nd.
const SKEW_DIVISOR: i64 = oss_cluster::lease::SKEW_MARGIN_DIVISOR;

/// What the cluster register says, put in force by the settings poll.
static ON: AtomicBool = AtomicBool::new(true);

/// Puts what `source` (the cluster register) says in force.
pub fn apply(source: &dyn Source) {
    let on = GIVE_UP_ON_LEASE_LOSS
        .get(source)
        .unwrap_or_else(|_| GIVE_UP_ON_LEASE_LOSS.default());
    ON.store(on, Ordering::Relaxed);
}

/// Whether forwards give up on a lost owner, as the register last said.
pub(crate) fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Whether `lease` ran out by `now_millis` on this node's clock, with the
/// skew margin added: past the moment a takeover may revoke it (which
/// judges the raw expiry) and the owner stopped itself (a margin before
/// it). A lease that does not say its lifetime (an older build) or has no
/// expiry is never judged so.
pub(crate) fn lapsed(lease: &NodeLease, now_millis: i64) -> bool {
    let Some(lifetime) = lease.lifetime_millis.filter(|l| *l > 0) else {
        return false;
    };
    lease.expires_at_millis > 0
        && now_millis
            > lease
                .expires_at_millis
                .saturating_add(lifetime.checked_div(SKEW_DIVISOR).unwrap_or(0))
}

/// Whether the process `lease` names is gone from `leases` by `now_millis`:
/// no unrevoked lease of that node and process, or its lease ran out.
pub(crate) fn gone_from<L: Leases>(leases: &L, lease: &NodeLease, now_millis: i64) -> bool {
    !leases.current().iter().any(|l| {
        l.node_id == lease.node_id
            && l.ephemeral_id == lease.ephemeral_id
            && !l.revoked
            && !lapsed(l, now_millis)
    })
}

#[cfg(test)]
#[path = "forward_lapse_tests.rs"]
mod tests;
