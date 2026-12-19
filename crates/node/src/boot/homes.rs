//! Where a node's registers live: the plugins' in the state group with
//! `serverless.state.backend: group`, the catalog's too with
//! `serverless.state.metadata.backend: group`; everything else in the
//! object store.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::BlobStore;
use oss_cluster::lease::LeaseClock;
use oss_transport::auth::Authenticator;
use oss_transport::client::Client;

use super::{BootError, NodeConfig};
use crate::cost_stats::CostParts;
use crate::cost_tap::CostTap;
use crate::index_cache::IndexCache;
use crate::meta_registers::MetaRegisters;
use crate::state_role::{LeaseView, group_backend};

/// The node's cost counters, the guard of the plugins' registers, and the
/// homes of its metadata registers. Calls to the group are counted in the
/// counters' group section.
pub(super) fn of(
    config: &NodeConfig,
    (tap, store): (Arc<CostTap>, &Arc<dyn BlobStore>),
    at: (
        &LeaseView,
        &Arc<dyn LeaseClock>,
        &Arc<Client>,
        &Arc<Authenticator>,
    ),
) -> (Arc<CostParts>, oss_meta::PluginStateGuard, MetaRegisters) {
    let group = group_backend(&config.state_role.group, &config.state_role.addresses, at);
    // Reading the setting refused `metadata` without a group.
    let catalog = group.clone().filter(|_| config.state_role.metadata);
    let (cost, guard) = crate::cost_stats::start(tap, store, group);
    let registers = match catalog {
        // Reading the setting refused `members` without the catalog there.
        // Reading the setting refused `shards` without the leases there.
        Some(group) if config.state_role.shards => {
            let metered = cost.metered(group);
            MetaRegisters::catalog_in(Arc::clone(&metered))
                .with_members(Arc::clone(&metered))
                .with_shards(metered)
        }
        Some(group) if config.state_role.members => {
            let metered = cost.metered(group);
            MetaRegisters::catalog_in(Arc::clone(&metered)).with_members(metered)
        }
        Some(group) => MetaRegisters::catalog_in(cost.metered(group)),
        None => MetaRegisters::default(),
    };
    (cost, guard, registers)
}

/// The node's index cache, or none with `index_confirm_millis` 0: over the
/// catalog's change stripes, watched through the catalog's change feed when
/// the catalog is held in the state group.
pub(super) fn index_cache(
    config: &NodeConfig,
    registers: &MetaRegisters,
    store: &Arc<dyn BlobStore>,
) -> Result<Option<Arc<IndexCache>>, BootError> {
    if config.index_confirm_millis == 0 {
        return Ok(None);
    }
    let window = Duration::from_millis(config.index_confirm_millis);
    let cache = registers
        .index_cache(
            (Arc::clone(store), &config.base),
            window,
            Box::new(Instant::now),
        )
        .map_err(super::support::cluster)?;
    // ALLOC: one cache a node.
    Ok(Some(Arc::new(cache)))
}
