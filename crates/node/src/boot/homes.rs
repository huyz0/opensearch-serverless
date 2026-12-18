//! Where a node's registers live: the plugins' in the state group with
//! `serverless.state.backend: group`, the catalog's too with
//! `serverless.state.metadata.backend: group`; everything else in the
//! object store.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_cluster::lease::{LeaseClock, Membership};
use oss_transport::auth::Authenticator;
use oss_transport::client::Client;

use super::NodeConfig;
use crate::cost_stats::CostParts;
use crate::cost_tap::CostTap;
use crate::meta_registers::MetaRegisters;
use crate::state_role::group_backend;

/// The node's cost counters, the guard of the plugins' registers, and the
/// homes of its metadata registers. Calls to the group are counted in the
/// counters' group section.
pub(super) fn of(
    config: &NodeConfig,
    (tap, store): (Arc<CostTap>, &Arc<dyn BlobStore>),
    at: (
        &Arc<Membership>,
        &Arc<dyn LeaseClock>,
        &Arc<Client>,
        &Arc<Authenticator>,
    ),
) -> (Arc<CostParts>, oss_meta::PluginStateGuard, MetaRegisters) {
    let group = group_backend(&config.state_role.group, at);
    // Reading the setting refused `metadata` without a group.
    let catalog = group.clone().filter(|_| config.state_role.metadata);
    let (cost, guard) = crate::cost_stats::start(tap, store, group);
    let registers = match catalog {
        Some(group) => MetaRegisters::catalog_in(cost.metered(group)),
        None => MetaRegisters::default(),
    };
    (cost, guard, registers)
}
