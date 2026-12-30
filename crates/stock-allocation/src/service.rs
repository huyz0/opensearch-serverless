//! `AllocationService`: start shards, fail shards and drop dead nodes'
//! copies, then build the next state; a failed-shard round and a reroute
//! end with the allocators (`reroute.rs`).
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/routing/allocation/AllocationService.java`
//! at 3.10.0 (`applyStartedShards`, `applyFailedShards`,
//! `disassociateDeadNodes`, `removeDelayMarkers`, `buildResult`) with
//! `RoutingTable.Builder.updateNodes`. Each round shuffles the unassigned
//! copies first, as Java's does, with the host's draws.

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::map::Map;
use oss_stock_cluster_state::metadata::Metadata;
use oss_stock_cluster_state::routing::shard::{RawException, ShardRouting};
use oss_stock_cluster_state::routing::{IndexRoutingTable, IndexShardRoutingTable, RoutingTable};
use oss_stock_cluster_state::wire::settings::Settings;

use crate::Clock;
use crate::allocation::RoutingAllocation;
use crate::changes::Changes;
use crate::cluster_info::ClusterInfo;
use crate::copy::{Copy, ShardId};
use crate::delay::DelayClock;
use crate::error::AllocationError;
use crate::gateway::{self, Fetch, GatewayCache};
use crate::ids::AllocationIds;
use crate::java_hash::JavaHashSet;
use crate::metadata_update::{StaleShard, apply_changes, index_safe, remove_stale_ids};
use crate::nodes::RoutingNodes;
use crate::random::Randomness;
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
    /// The node the request names the copy on (the routing entry's
    /// current node), which the round's allocators then leave out for the
    /// shard, even when an earlier entry already failed the copy.
    pub node: String,
}

/// What the host lends a round: the times it kept from the last round,
/// the clock, new allocation ids, and the draws it shuffles with.
pub struct Host<'h> {
    /// The unassigned copies' monotonic times from the last round.
    pub delays: &'h DelayClock,
    /// The clock.
    pub clock: &'h Clock,
    /// New allocation ids.
    pub ids: &'h mut dyn AllocationIds,
    /// The draws shuffles take.
    pub random: &'h mut dyn Randomness,
    /// The gateway allocators' batches and the data nodes' answers.
    pub gateway: &'h mut GatewayCache,
    /// Disk usages and shard sizes from the nodes' stats
    /// ([`ClusterInfo::empty`] when there are none).
    pub cluster_info: &'h ClusterInfo,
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
    /// The fetches to send to data nodes, whether or not `state` is
    /// published. Hand back every one's answer, exactly once, with
    /// [`GatewayCache::answer`], a transport error or timeout as a
    /// [`FetchAnswer::Failed`](crate::FetchAnswer::Failed): a fetch never
    /// answered keeps its batch waiting until the node leaves or the
    /// cache is cleaned.
    pub fetches: Vec<Fetch>,
    /// Whether to reroute again once the state is applied, as Java's
    /// gateway asks after data came back with failed or ignored nodes.
    /// Like the answers' reroutes, it may be coalesced with others
    /// pending, as Java's reroute service does.
    pub reroute: bool,
}

/// `AllocationService`, sans-IO: the host lends each round a [`Host`].
#[derive(Debug, Clone)]
pub struct AllocationService {
    pub(crate) node_settings: Settings,
    /// Whether rounds end with the balanced allocator.
    pub(crate) allocators: bool,
    /// Whether the balancer takes the copies Java's gateway allocators
    /// would place (else such a round is refused).
    pub(crate) no_gateway: bool,
}

impl Default for AllocationService {
    fn default() -> Self {
        Self::new(Settings::default())
    }
}

impl AllocationService {
    /// A service whose rounds read `node_settings` under the cluster's
    /// (`RoutingAllocation.clusterSettings`), with the stock deciders and
    /// the balanced allocator. The gateway allocators are not ported: a
    /// round with an unassigned copy they would place (a primary recovering
    /// from its store or a snapshot, a replica not new with its index) is
    /// refused.
    pub fn new(node_settings: Settings) -> Self {
        Self {
            node_settings,
            allocators: true,
            no_gateway: false,
        }
    }

    /// As [`AllocationService::new`], but the balancer places every
    /// unassigned copy, as Java's does with a gateway that places nothing
    /// (`NoopGatewayAllocator`).
    pub fn without_gateway(node_settings: Settings) -> Self {
        Self {
            node_settings,
            allocators: true,
            no_gateway: true,
        }
    }

    /// A service whose allocators place and move nothing: each round is
    /// its routing core alone.
    pub fn routing_only(node_settings: Settings) -> Self {
        Self {
            node_settings,
            allocators: false,
            no_gateway: true,
        }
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
        host: &mut Host<'_>,
    ) -> Result<Outcome, AllocationError> {
        if started.is_empty() {
            return Ok(unchanged(host.delays));
        }
        guard(state)?;
        let mut nodes = RoutingNodes::new(state, host.delays, host.clock.nanos)?;
        nodes.shuffle_unassigned(host.random);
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
            nodes.start_shard(slot, &mut changes, host.ids)?;
        }
        let shards: Vec<ShardId> = started.iter().map(|c| c.shard.clone()).collect();
        gateway::applied_started(host.gateway, &shards);
        build_result(state, &state.metadata, &nodes, &changes)
    }

    /// The round of [`Self::apply_failed_shards`].
    fn failed_round(
        &self,
        state: &ClusterState,
        failed: &[FailedShard],
        stale: &[StaleShard],
        host: &mut Host<'_>,
    ) -> Result<Outcome, AllocationError> {
        if failed.is_empty() && stale.is_empty() {
            return Ok(unchanged(host.delays));
        }
        guard(state)?;
        let pruned = remove_stale_ids(&state.metadata, stale)?.map(|metadata| {
            let mut tmp = state.clone();
            tmp.metadata = metadata;
            tmp
        });
        let tmp = pruned.as_ref().unwrap_or(state);
        let mut nodes = RoutingNodes::new(tmp, host.delays, host.clock.nanos)?;
        nodes.shuffle_unassigned(host.random);
        let mut round =
            RoutingAllocation::owning(nodes, tmp, &self.node_settings, host.clock.nanos)
                .with_cluster_info(host.cluster_info);
        let mut changes = Changes::default();
        for entry in failed {
            index_safe(&tmp.metadata, &entry.copy.shard)?;
            let slot = slot_of(round.routing_nodes(), &entry.copy);
            let current = slot.and_then(|s| round.routing_nodes().at(s)).cloned();
            round.ignore_shard_for_node(&entry.copy.shard, &entry.node);
            let (Some(slot), Some(copy)) = (slot, current) else {
                // Failed in an earlier step of this round, or long gone.
                continue;
            };
            let info = failed_shard(
                &copy,
                &entry.message,
                entry.failure.clone(),
                host.clock.millis,
            );
            if entry.mark_as_stale {
                changes.remove_allocation_id(&copy);
            }
            round
                .routing_nodes_mut()
                .fail_shard(slot, &info, host.clock.nanos, &mut changes)?;
        }
        let shards: Vec<ShardId> = failed.iter().map(|f| f.copy.shard.clone()).collect();
        gateway::applied_failed(host.gateway, &shards);
        self.reroute_round(&mut round, &mut changes, host)?;
        let nodes = round.into_routing_nodes();
        build_result(state, &tmp.metadata, &nodes, &changes)
    }

    /// `applyFailedShards`: stale ids leave their in-sync sets, then each
    /// failed copy still in the table fails (one already gone is skipped),
    /// then the round reroutes.
    ///
    /// # Errors
    ///
    /// [`AllocationError::IndexNotFound`] for an unknown index;
    /// [`AllocationError::Setting`] for a setting that does not parse;
    /// [`AllocationError::Unsupported`] while the cluster migrates to a
    /// remote store; a decider's error.
    pub fn apply_failed_shards(
        &self,
        state: &ClusterState,
        failed: &[FailedShard],
        stale: &[StaleShard],
        host: &mut Host<'_>,
    ) -> Result<Outcome, AllocationError> {
        let outcome = self.failed_round(state, failed, stale, host);
        finish(outcome, host.gateway)
    }

    /// `disassociateDeadNodes` without the reroute: every copy on a node
    /// that is no longer a data node of the cluster fails as `NODE_LEFT`,
    /// delayed when its index's node-left timeout is above zero. Java's
    /// `disassociateDeadNodes(state, true, ..)` then reroutes: call
    /// [`Self::reroute`] on the result (the state given when nothing
    /// changed) with the returned delays, which draws its own shuffle as
    /// Java's does.
    ///
    /// # Errors
    ///
    /// As [`Self::apply_failed_shards`].
    pub fn disassociate_dead_nodes(
        &self,
        state: &ClusterState,
        host: &mut Host<'_>,
    ) -> Result<Outcome, AllocationError> {
        guard(state)?;
        let (delays, clock) = (host.delays, host.clock);
        let mut nodes = RoutingNodes::new(state, delays, clock.nanos)?;
        nodes.shuffle_unassigned(host.random);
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
    pub(crate) fn remove_delay_markers(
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

pub(crate) fn guard(state: &ClusterState) -> Result<(), AllocationError> {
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

/// Hands a round's fetches and reroute request to its outcome; a round
/// that failed takes back the fetches it marked, which will never be
/// sent, so the next round asks those nodes again, while answers to
/// fetches sent before still count.
pub(crate) fn finish(
    outcome: Result<Outcome, AllocationError>,
    cache: &mut GatewayCache,
) -> Result<Outcome, AllocationError> {
    match outcome {
        Ok(mut outcome) => {
            (outcome.fetches, outcome.reroute) = cache.take_requests();
            Ok(outcome)
        }
        Err(e) => {
            cache.unsent();
            Err(e)
        }
    }
}

pub(crate) fn unchanged(delays: &DelayClock) -> Outcome {
    Outcome {
        state: None,
        delays: delays.clone(),
        fetches: Vec::new(),
        reroute: false,
    }
}

/// `buildResult`: the routing table from the nodes, at the old table's
/// version, and the metadata the changes imply.
pub(crate) fn build_result(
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
        fetches: Vec::new(),
        reroute: false,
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
