//! The routing core of `AllocationService`: start shards, fail shards and
//! drop dead nodes' copies, then build the next state.
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/routing/allocation/AllocationService.java`
//! at 3.10.0 (`applyStartedShards`, `applyFailedShards`,
//! `disassociateDeadNodes`, `removeDelayMarkers`, `buildResult`) with
//! `RoutingTable.Builder.updateNodes`. The allocators that place
//! unassigned copies come later: a failed-shard round here ends with the
//! delay markers alone, as Java's would with allocators that place
//! nothing.
//!
//! One deviation: Java shuffles the unassigned copies at the start of
//! each of these rounds; here they keep the table's order. Nothing in
//! these rounds reads that order, and the routing table Java writes
//! groups copies by shard, so only two unassigned copies of one shard
//! could come out swapped.

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::map::Map;
use oss_stock_cluster_state::metadata::Metadata;
use oss_stock_cluster_state::routing::shard::{RawException, ShardRouting};
use oss_stock_cluster_state::routing::{IndexRoutingTable, IndexShardRoutingTable, RoutingTable};
use oss_stock_cluster_state::wire::settings::Settings;

use crate::Clock;
use crate::changes::Changes;
use crate::copy::{Copy, ShardId};
use crate::delay::DelayClock;
use crate::error::AllocationError;
use crate::ids::AllocationIds;
use crate::java_hash::JavaHashSet;
use crate::metadata_update::{StaleShard, apply_changes, index_safe, remove_stale_ids};
use crate::nodes::RoutingNodes;
use crate::settings::{cluster_settings, migrating_to_remote_store};
use crate::unassigned::{failed_shard, node_left_timeout_nanos, plain, reason, remaining_delay};

/// A copy named by its allocation id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyRef {
    /// The shard.
    pub shard: ShardId,
    /// The copy's allocation id.
    pub allocation_id: String,
}

/// A copy that failed (`FailedShard`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedShard {
    /// The copy.
    pub copy: CopyRef,
    /// Why, in words.
    pub message: String,
    /// The failure, as the shard-failed request carried it.
    pub failure: Option<RawException>,
    /// Whether its id leaves the in-sync set.
    pub mark_as_stale: bool,
}

/// What a round made.
#[derive(Debug, Clone)]
pub struct Outcome {
    /// The next state, or `None` when the round changed nothing (Java
    /// returns the same instance). Its version and uuid are the state's
    /// before: the publisher sets them.
    pub state: Option<ClusterState>,
    /// The unassigned copies' monotonic times, for the next round.
    pub delays: DelayClock,
}

/// The routing core of `AllocationService`, sans-IO: the host supplies the
/// clock, new allocation ids and the times it kept from the last round.
#[derive(Debug, Clone, Default)]
pub struct AllocationService {
    node_settings: Settings,
}

impl AllocationService {
    /// A service whose rounds read `node_settings` under the cluster's
    /// (`RoutingAllocation.clusterSettings`).
    pub fn new(node_settings: Settings) -> Self {
        Self { node_settings }
    }

    /// `applyStartedShards`: each initializing copy starts, replicas
    /// first. Java does not reroute here.
    ///
    /// # Errors
    ///
    /// [`AllocationError::NotInitializing`] for a copy that is not an
    /// initializing copy of the table; [`AllocationError::IndexNotFound`]
    /// for an unknown index; [`AllocationError::Unsupported`] while the
    /// cluster migrates to a remote store.
    pub fn apply_started_shards(
        &self,
        state: &ClusterState,
        started: &[CopyRef],
        delays: &DelayClock,
        clock: &Clock,
        ids: &mut dyn AllocationIds,
    ) -> Result<Outcome, AllocationError> {
        if started.is_empty() {
            return Ok(unchanged(delays));
        }
        guard(state)?;
        let mut nodes = RoutingNodes::new(state, delays, clock.nanos)?;
        let mut changes = Changes::default();
        let mut ordered: Vec<&CopyRef> = started.iter().collect();
        // Starting a primary relocation target can reinitialize replicas.
        ordered.sort_by_key(|c| {
            nodes
                .copy_by_allocation_id(&c.shard, &c.allocation_id)
                .is_some_and(Copy::primary)
        });
        for entry in ordered {
            index_safe(&state.metadata, &entry.shard)?;
            let slot = nodes
                .copy_by_allocation_id(&entry.shard, &entry.allocation_id)
                .filter(|c| c.initializing())
                .and_then(|_| slot_of(&nodes, entry))
                .ok_or_else(|| AllocationError::NotInitializing {
                    shard: entry.shard.to_string(),
                    allocation_id: entry.allocation_id.clone(),
                })?;
            nodes.start_shard(slot, &mut changes, ids)?;
        }
        build_result(state, &state.metadata, &nodes, &changes)
    }

    /// `applyFailedShards`: stale ids leave their in-sync sets, then each
    /// failed copy still in the table fails (one already gone is skipped),
    /// then the delay markers whose time is up are cleared.
    ///
    /// # Errors
    ///
    /// [`AllocationError::IndexNotFound`] for an unknown index;
    /// [`AllocationError::Setting`] for a delay timeout that does not
    /// parse; [`AllocationError::Unsupported`] while the cluster migrates
    /// to a remote store.
    pub fn apply_failed_shards(
        &self,
        state: &ClusterState,
        failed: &[FailedShard],
        stale: &[StaleShard],
        delays: &DelayClock,
        clock: &Clock,
    ) -> Result<Outcome, AllocationError> {
        if failed.is_empty() && stale.is_empty() {
            return Ok(unchanged(delays));
        }
        guard(state)?;
        let pruned = remove_stale_ids(&state.metadata, stale)?;
        let metadata = pruned.as_ref().unwrap_or(&state.metadata);
        let mut nodes = RoutingNodes::new(state, delays, clock.nanos)?;
        let mut changes = Changes::default();
        for entry in failed {
            index_safe(metadata, &entry.copy.shard)?;
            let Some(slot) = slot_of(&nodes, &entry.copy) else {
                // Failed in an earlier step of this round, or long gone.
                continue;
            };
            let copy = nodes
                .at(slot)
                .cloned()
                .ok_or_else(|| AllocationError::inconsistent("a slot emptied while read"))?;
            let info = failed_shard(&copy, &entry.message, entry.failure.clone(), clock.millis);
            if entry.mark_as_stale {
                changes.remove_allocation_id(&copy);
            }
            nodes.fail_shard(slot, &info, clock.nanos, &mut changes)?;
        }
        self.remove_delay_markers(metadata, &mut nodes, &mut changes, clock)?;
        build_result(state, metadata, &nodes, &changes)
    }

    /// `disassociateDeadNodes` without the reroute: every copy on a node
    /// that is no longer a data node of the cluster fails as `NODE_LEFT`,
    /// delayed when its index's node-left timeout is above zero.
    ///
    /// # Errors
    ///
    /// As [`Self::apply_failed_shards`].
    pub fn disassociate_dead_nodes(
        &self,
        state: &ClusterState,
        delays: &DelayClock,
        clock: &Clock,
    ) -> Result<Outcome, AllocationError> {
        guard(state)?;
        let mut nodes = RoutingNodes::new(state, delays, clock.nanos)?;
        let mut changes = Changes::default();
        let settings = cluster_settings(&self.node_settings, &state.metadata);
        for node_id in nodes.node_ids_in_java_order() {
            let live = state
                .nodes
                .nodes
                .get(&node_id)
                .is_some_and(|n| n.roles.iter().any(|r| r.can_contain_data));
            if live {
                continue;
            }
            for slot in nodes.slots_on(&node_id) {
                let Some(copy) = nodes.at(slot).cloned() else {
                    continue;
                };
                let index = index_safe(&state.metadata, &copy.shard)?;
                let delayed = node_left_timeout_nanos(&index.settings, &settings)? > 0;
                let info = plain(
                    reason::NODE_LEFT,
                    format!("node_left [{node_id}]"),
                    clock.millis,
                    delayed,
                );
                nodes.fail_shard(slot, &info, clock.nanos, &mut changes)?;
            }
            nodes.remove_node(&node_id);
        }
        if !changes.changed() {
            return Ok(unchanged(delays));
        }
        build_result(state, &state.metadata, &nodes, &changes)
    }

    /// `removeDelayMarkers`: a delayed copy whose node-left timeout has
    /// passed is no longer delayed.
    fn remove_delay_markers(
        &self,
        metadata: &Metadata,
        nodes: &mut RoutingNodes,
        changes: &mut Changes,
        clock: &Clock,
    ) -> Result<(), AllocationError> {
        let settings = cluster_settings(&self.node_settings, metadata);
        for copy in nodes.unassigned_mut() {
            let Some(info) = copy.routing.unassigned_info.as_mut().filter(|i| i.delayed) else {
                continue;
            };
            let index = index_safe(metadata, &copy.shard)?;
            let timeout = node_left_timeout_nanos(&index.settings, &settings)?;
            if remaining_delay(clock.nanos, copy.unassigned_nanos, timeout) == 0 {
                info.delayed = false;
                changes.moved();
            }
        }
        Ok(())
    }
}

fn guard(state: &ClusterState) -> Result<(), AllocationError> {
    if migrating_to_remote_store(&state.metadata) {
        return Err(AllocationError::unsupported(
            "allocation while migrating to a remote store",
            "cluster.remote_store.compatibility_mode is mixed",
        ));
    }
    if crate::deciders::restore_in_progress::restores(state)?.is_some_and(|r| !r.entries.is_empty())
    {
        // RestoreInProgressUpdater is not ported.
        return Err(AllocationError::unsupported(
            "allocation during a snapshot restore",
            "the state carries restore entries",
        ));
    }
    Ok(())
}

fn slot_of(nodes: &RoutingNodes, entry: &CopyRef) -> Option<crate::nodes::Slot> {
    nodes.by_allocation_id(&entry.shard, &entry.allocation_id)
}

fn unchanged(delays: &DelayClock) -> Outcome {
    Outcome {
        state: None,
        delays: delays.clone(),
    }
}

/// `buildResult`: the routing table from the nodes, at the old table's
/// version, and the metadata the changes imply.
fn build_result(
    state: &ClusterState,
    metadata: &Metadata,
    nodes: &RoutingNodes,
    changes: &Changes,
) -> Result<Outcome, AllocationError> {
    debug_assert_eq!(nodes.recount(), Ok(()), "recovery tallies drifted");
    let table = table_of(&state.routing_table, nodes);
    let next_metadata = apply_changes(metadata, &table, changes)?;
    let mut next = state.clone();
    next.metadata = next_metadata.unwrap_or_else(|| metadata.clone());
    next.routing_table = table;
    let delays = DelayClock::of(nodes.unassigned().iter().chain(nodes.ignored()));
    Ok(Outcome {
        state: Some(next),
        delays,
    })
}

/// The table `nodes` make, for the crate's tests.
#[cfg(test)]
pub(crate) fn table_for_tests(state: &ClusterState, nodes: &RoutingNodes) -> RoutingTable {
    table_of(&state.routing_table, nodes)
}

/// `RoutingTable.Builder.updateNodes`: assigned copies (relocation targets
/// are their sources' second entry), then the unassigned and ignored ones,
/// by index in the old table's order and by shard number.
fn table_of(old: &RoutingTable, nodes: &RoutingNodes) -> RoutingTable {
    let all = nodes
        .table_copies()
        .into_iter()
        .chain(nodes.unassigned())
        .chain(nodes.ignored());
    let mut by_index: std::collections::HashMap<&str, Vec<&Copy>> =
        std::collections::HashMap::new();
    // Java's map of index builders, filled as copies are met, then put
    // into a fresh map of the table: that map's order is the wire's.
    let mut met = JavaHashSet::new();
    for copy in all {
        let name = copy.shard.index.name.as_str();
        met.insert(name);
        // ALLOC: one entry per copy of the table.
        by_index.entry(name).or_default().push(copy);
    }
    let mut table_names = JavaHashSet::new();
    for name in met.ordered() {
        table_names.insert(name);
    }
    let mut indices = Map::new();
    for name in table_names.ordered() {
        let (Some(copies), Some(table)) = (by_index.remove(name), old.indices.get(name)) else {
            continue;
        };
        let mut numbers: Vec<i32> = copies.iter().map(|c| c.shard.id).collect();
        numbers.sort_unstable();
        numbers.dedup();
        let mut shards = Map::new();
        for number in numbers {
            let routings: Vec<ShardRouting> = copies
                .iter()
                .filter(|c| c.shard.id == number)
                .map(|c| c.routing.clone())
                .collect();
            shards.insert(
                number,
                IndexShardRoutingTable {
                    shard_id: number,
                    shards: routings,
                },
            );
        }
        indices.insert(
            name.to_owned(),
            std::sync::Arc::new(IndexRoutingTable {
                index: table.index.clone(),
                shards,
            }),
        );
    }
    RoutingTable {
        version: old.version,
        indices,
    }
}
