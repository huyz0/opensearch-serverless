//! The node pack collector on a member (`docs/specs/stock-pack-collect`).
//! A member writes its shards' bytes into node packs, and the serverless
//! collector ([ADR 0025](../../../../../docs/adr/0025-node-pack-collection.md))
//! deletes a pack once nothing names it. On a member four things differ:
//!
//! - **References are the commit registers alone.** A member's index
//!   descriptors are its own projection of the applied state, which can lag
//!   or leave an index out, so a pass reads each shard's commit register
//!   straight from its key, which names the incarnation. A deleted index's
//!   packs go once the reclaim removes its registers.
//! - **A pass runs only while the member follows the manager** (its fence
//!   holds) and has applied a state.
//! - **A stock snapshot in progress holds its indices' packs:** the export
//!   reads files where the commit put them, and a merge meanwhile could
//!   leave a pack it reads unnamed.
//! - **A release in progress holds its index's packs** for the same reason:
//!   the release copies the shards' files from where the commits put them
//!   (`docs/specs/unlisted-indices`, AC-21). It marks the index with
//!   [`RELEASE_MARK`] on the stock cluster, its value naming the index's
//!   uuid, so a copy of the index (a snapshot restored, a clone) carries a
//!   mark that holds nothing.
//!
//! The election and costs are the serverless collector's: one member a
//! ten-minute window, chosen over the bucket leases.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use oss_mem::MemoryBudget;
use oss_stock_cluster_state::customs::snapshots::Snapshots;
use oss_stock_cluster_state::customs::value::Value;
use oss_writer::pack::{IndexHolds, PackError};

use super::super::catalog::marker::RELEASE_MARK;
use super::super::catalog::view::UUID_KEY;
use super::bucket::Bucket;
use super::closed::Applied;
use crate::boot::pack_collect::collect_packs_as;
use crate::boot::renew::Renewal;
use crate::pack_pass::StockPass;

/// Starts the member's collector thread when its node packs collect; `None`
/// otherwise. `holding` is the fence's.
pub(crate) fn collect_packs(
    bucket: &Bucket,
    budget: &MemoryBudget,
    holding: Arc<AtomicBool>,
    applied: Applied,
) -> Option<Renewal> {
    let collect = bucket.config.node_packs.as_ref().is_some_and(|p| p.collect);
    collect_packs_as(
        (collect, bucket.registers.clone()),
        &bucket.config,
        (&bucket.store, &bucket.membership, &bucket.clock, budget),
        Some(stock_pass(holding, applied)),
    )
}

/// A member's pass: open while the fence holds and a state is applied, and
/// holding the indices of the stock snapshots and releases in progress.
fn stock_pass(holding: Arc<AtomicBool>, applied: Applied) -> StockPass {
    let gate_state = Arc::clone(&applied);
    StockPass {
        gate: Box::new(move || holding.load(Ordering::Acquire) && gate_state().is_some()),
        // ALLOC: one source, once a member.
        holds: Arc::new(StockHolds(applied)),
    }
}

/// The indices of the stock snapshots and releases in progress in the
/// applied state.
struct StockHolds(Applied);

impl IndexHolds for StockHolds {
    fn holds(&self, index: &str, uuid: &str) -> Result<bool, PackError> {
        let state = (self.0)().ok_or(PackError::Unreadable("no applied state"))?;
        Ok(snapshotting(&state, index) || releasing(&state, index, uuid))
    }
}

/// Whether incarnation `uuid` of `index` carries a [`RELEASE_MARK`] naming
/// it in `state`. A mark that does not read as one (a list, say) holds,
/// as an unread snapshots entry does; a mark naming another uuid (one a
/// copy of the index inherited) holds nothing.
pub(crate) fn releasing(
    state: &oss_stock_cluster_state::ClusterState,
    index: &str,
    uuid: &str,
) -> bool {
    use oss_stock_cluster_state::wire::settings::SettingValue;
    let Some(meta) = state.metadata.indices.get(index) else {
        return false;
    };
    let own = meta.settings.get(UUID_KEY) == Some(uuid);
    match meta.settings.0.iter().find(|(k, _)| k == RELEASE_MARK) {
        None | Some((_, SettingValue::Null)) => false,
        Some((_, SettingValue::String(mark))) => {
            own && mark
                .split_once(':')
                .is_some_and(|(of, id)| of == uuid && !id.is_empty())
        }
        Some(_) => own,
    }
}

/// Whether a snapshot or clone in progress in `state` covers `index`. A
/// snapshots entry this build cannot read holds every index.
pub(crate) fn snapshotting(state: &oss_stock_cluster_state::ClusterState, index: &str) -> bool {
    let Some(custom) = state.customs.get(Snapshots::NAME) else {
        return false;
    };
    custom.as_any().downcast_ref::<Snapshots>().is_none_or(|s| {
        s.entries
            .iter()
            .any(|e| e.indices.iter().any(|i| i.name == index))
    })
}

#[cfg(test)]
#[path = "packs_tests.rs"]
mod tests;
