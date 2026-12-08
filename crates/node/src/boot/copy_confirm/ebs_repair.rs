//! The repair of lost holders (docs/specs/ebs-repair) on a holder: a thread
//! of its own, a tick each refresh period, over the node's membership and
//! the state store; the grace (stock's
//! `cluster.routing.allocation.unassigned.node_left.delayed_timeout`)
//! followed from the cluster register.

use std::sync::{Arc, OnceLock};

use oss_blob::BlobStore;
use oss_blob::state::BlobState;
use oss_cluster::lease::{LeaseClock, Membership};

use crate::boot::BootError;
use crate::boot::config::NodeConfig;
use crate::boot::renew::Renewal;
use crate::ebs_repair::{MembershipFleet, Repair, Seams, StoreRecords};

/// Starts the repair, and leaves it in `slot` for node stats.
///
/// # Errors
///
/// The thread cannot start.
pub(in crate::boot) fn start(
    config: &NodeConfig,
    (store, membership, clock): (&Arc<dyn BlobStore>, &Arc<Membership>, &Arc<dyn LeaseClock>),
    live: Arc<oss_types::settings::Live>,
    slot: &OnceLock<Arc<Repair>>,
) -> Result<Renewal, BootError> {
    let clock = Arc::clone(clock);
    let repair = Arc::new(Repair::new(
        &config.node_id,
        Seams {
            fleet: Box::new(MembershipFleet::new(
                Arc::clone(membership),
                Arc::clone(store),
                &config.base,
            )),
            records: Box::new(StoreRecords::new(
                Arc::new(BlobState::new(Arc::clone(store))),
                &config.base,
            )),
            now: Box::new(move || clock.now_millis()),
            grace: Box::new(move || {
                let millis = crate::copy_tuning::node_left_delayed_millis(&*live.current());
                i64::try_from(millis).unwrap_or(i64::MAX)
            }),
        },
    ));
    slot.set(Arc::clone(&repair)).ok();
    Renewal::spawn_named("ebs-repair", config.refresh_every(), move || repair.tick())
        .map_err(|e| BootError::Cluster(format!("the ebs repair thread: {e}")))
}
