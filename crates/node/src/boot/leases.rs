//! The node's membership, and the write-log epochs an earlier process of
//! this node left in its lease, both read in the home the node's
//! registers keep leases in.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_cluster::{LeaseClock, LeaseConfig, Membership};
use oss_format::NodeLogEpoch;

use super::support::{cluster, earlier_epochs};
use super::{BootError, NodeConfig};
use crate::meta_registers::MetaRegisters;

/// The membership over the deployment's leases, a fleet of at most
/// `max_members`, and the epochs this node's lease names now.
pub(super) fn membership(
    (config, registers): (&NodeConfig, &MetaRegisters),
    store: &Arc<dyn BlobStore>,
    clock: &Arc<dyn LeaseClock>,
    max_members: usize,
) -> Result<(Arc<Membership>, Vec<NodeLogEpoch>), BootError> {
    let lease = LeaseConfig {
        ttl_millis: config.lease_ttl_millis,
        max_members,
        conditional_deletes: false,
    };
    let made = registers
        .membership(Arc::clone(store), &config.base, Arc::clone(clock), lease)
        .map_err(cluster)?;
    made.set_takeover_probe(config.early_revoke);
    let inherited = earlier_epochs(
        registers.lease_state(store).as_ref(),
        &config.base,
        &config.node_id,
    )?;
    // ALLOC: one membership, once a node.
    Ok((Arc::new(made), inherited))
}

#[cfg(test)]
#[path = "leases_tests.rs"]
mod tests;
