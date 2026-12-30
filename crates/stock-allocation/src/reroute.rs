//! `AllocationService.reroute`: the delay markers whose time is up are
//! cleared, the unassigned copies sorted by priority, then the balanced
//! allocator places, moves and balances copies.
//!
//! Ported from `AllocationService.java` at 3.10.0 (`reroute`,
//! `removeDelayMarkers`, `allocateExistingUnassignedShards`) and
//! `AutoExpandReplicas.java` (`getAutoExpandReplicaChanges`). Not yet
//! ported, so refused: the gateway allocators that place copies with data
//! on disk (unless the service runs without them, as Java's with a gateway
//! placing nothing), and the replica counts auto-expand rewrites.

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_stock_cluster_state::routing::recovery::RecoverySource;

use crate::allocation::{RoutingAllocation, is_search_node};
use crate::balancer::{self, Tools, java_cmp, priorities, priority_cmp};
use crate::changes::Changes;
use crate::deciders::Deciders;
use crate::decision::Kind;
use crate::error::AllocationError;
use crate::metadata_update::NUMBER_OF_REPLICAS;
use crate::nodes::RoutingNodes;
use crate::service::{AllocationService, Host, Outcome, build_result, guard, unchanged};
use crate::unassigned::reason;

const AUTO_EXPAND: &str = "index.auto_expand_replicas";
const AUTO_EXPAND_SEARCH: &str = "index.auto_expand_search_replicas";
const NUMBER_OF_SEARCH_REPLICAS: &str = "index.number_of_search_replicas";

impl AllocationService {
    /// `reroute(state, reason)`: `None` as the next state when nothing
    /// moved.
    ///
    /// # Errors
    ///
    /// A decider's error, a setting that does not parse, or
    /// [`AllocationError::Unsupported`] for what is not ported yet (an
    /// auto-expand change, a restore, a migration to a remote store,
    /// remote-capable indices).
    pub fn reroute(
        &self,
        state: &ClusterState,
        host: &mut Host<'_>,
    ) -> Result<Outcome, AllocationError> {
        guard(state)?;
        let mut nodes = RoutingNodes::new(state, host.delays, host.clock.nanos)?;
        nodes.shuffle_unassigned(host.random);
        let mut round =
            RoutingAllocation::owning(nodes, state, &self.node_settings, host.clock.nanos);
        if self.allocators {
            refuse_auto_expand(&round)?;
        }
        let mut changes = Changes::default();
        self.reroute_round(&mut round, &mut changes, host)?;
        if !changes.changed() {
            return Ok(unchanged(host.delays));
        }
        let nodes = round.into_routing_nodes();
        build_result(state, &state.metadata, &nodes, &changes)
    }

    /// `reroute(allocation)`.
    pub(crate) fn reroute_round(
        &self,
        round: &mut RoutingAllocation<'_>,
        changes: &mut Changes,
        host: &mut Host<'_>,
    ) -> Result<(), AllocationError> {
        let state = round.state();
        if let Some(dead) = round
            .routing_nodes()
            .node_ids_in_java_order()
            .into_iter()
            .find(|id| {
                !state
                    .nodes
                    .nodes
                    .get(id)
                    .is_some_and(|n| n.roles.iter().any(|r| r.can_contain_data))
            })
        {
            return Err(AllocationError::inconsistent(format!(
                "node [{dead}] left the cluster: disassociate dead nodes first"
            )));
        }
        self.remove_delay_markers(
            &state.metadata,
            round.routing_nodes_mut(),
            changes,
            host.clock,
        )?;
        // ALLOC: the unassigned copies, bounded by the routing table.
        let unassigned: Vec<_> = round.routing_nodes().unassigned().to_vec();
        let keys = priorities(round, &unassigned)?;
        round
            .routing_nodes_mut()
            .sort_unassigned_by(|a, b| priority_cmp(a, b, &keys));
        if self.allocators {
            if !self.no_gateway {
                refuse_gateway_copies(round.routing_nodes())?;
            }
            let deciders = Deciders::stock();
            let mut tools = Tools {
                changes,
                ids: host.ids,
                random: host.random,
            };
            balancer::allocate(round, &deciders, &mut tools)?;
        }
        Ok(())
    }
}

/// The copies `PrimaryShardAllocator` and `ReplicaShardAllocator` would
/// take (`isResponsibleFor`), refused while they are not ported.
fn refuse_gateway_copies(nodes: &RoutingNodes) -> Result<(), AllocationError> {
    let held = nodes.unassigned().iter().find(|copy| {
        if copy.primary() {
            matches!(
                copy.routing.recovery_source,
                Some(RecoverySource::ExistingStore { .. } | RecoverySource::Snapshot(_))
            )
        } else {
            copy.unassigned_info()
                .is_some_and(|info| info.reason != reason::INDEX_CREATED)
        }
    });
    match held {
        Some(copy) => Err(AllocationError::unsupported(
            "gateway allocation",
            format!(
                "[{}][{}] {} needs the gateway allocators",
                copy.shard.index.name,
                copy.shard.id,
                if copy.primary() { "primary" } else { "replica" }
            ),
        )),
        None => Ok(()),
    }
}

/// `getAutoExpandReplicaChanges` and `getAutoExpandSearchReplicaChanges`
/// as a guard: an open (or verified closed) index whose auto-expand range
/// wants another replica or search replica count.
fn refuse_auto_expand(round: &RoutingAllocation<'_>) -> Result<(), AllocationError> {
    let deciders = Deciders::stock();
    let state = round.state();
    // ALLOC: one name per index.
    let mut names: Vec<&String> = state.metadata.indices.iter().map(|(n, _)| n).collect();
    names.sort_by(|a, b| java_cmp(a, b));
    for &name in &names {
        let Some(index) = state.metadata.indices.get(name) else {
            continue;
        };
        let Some(desired) = desired_replicas(index, round, &deciders)? else {
            continue;
        };
        let current: i32 = index
            .settings
            .get(NUMBER_OF_REPLICAS)
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        if desired != current {
            return Err(AllocationError::unsupported(
                "auto-expanding replicas",
                format!("[{name}] would go from {current} to {desired} replicas"),
            ));
        }
    }
    for &name in &names {
        let Some(index) = state.metadata.indices.get(name) else {
            continue;
        };
        let Some(desired) = desired_search_replicas(index, round, &deciders)? else {
            continue;
        };
        let current: i32 = index
            .settings
            .get(NUMBER_OF_SEARCH_REPLICAS)
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        if desired != current {
            return Err(AllocationError::unsupported(
                "auto-expanding search replicas",
                format!("[{name}] would go from {current} to {desired} search replicas"),
            ));
        }
    }
    Ok(())
}

fn open(index: &IndexMetadata) -> bool {
    index.state == 0 || index.settings.get("index.verified_before_close") == Some("true")
}

/// `AutoExpandSearchReplicas.getDesiredNumberOfSearchReplicas`: counted
/// over the search nodes the deciders let the index expand to.
fn desired_search_replicas(
    index: &IndexMetadata,
    round: &RoutingAllocation<'_>,
    deciders: &Deciders,
) -> Result<Option<i32>, AllocationError> {
    if !open(index) {
        return Ok(None);
    }
    let Some((min, max)) = parse_range(AUTO_EXPAND_SEARCH, index.settings.get(AUTO_EXPAND_SEARCH))?
    else {
        return Ok(None);
    };
    let mut matching: i32 = 0;
    for (_, node) in round.state().nodes.nodes.iter() {
        let data = node.roles.iter().any(|r| r.can_contain_data);
        if !data || !is_search_node(node) {
            continue;
        }
        if deciders
            .should_auto_expand_to_node(index, node, round)?
            .kind()
            != Kind::No
        {
            matching = matching.saturating_add(1);
        }
    }
    let possible = matching.min(max);
    let wanted = min.max(possible);
    Ok((wanted <= possible).then_some(wanted))
}

fn desired_replicas(
    index: &IndexMetadata,
    round: &RoutingAllocation<'_>,
    deciders: &Deciders,
) -> Result<Option<i32>, AllocationError> {
    if !open(index) || index.settings.get("index.blocks.search_only") == Some("true") {
        return Ok(None);
    }
    let Some((min, max)) = parse_range(AUTO_EXPAND, index.settings.get(AUTO_EXPAND))? else {
        return Ok(None);
    };
    let mut matching: i32 = 0;
    for (_, node) in round.state().nodes.nodes.iter() {
        let data = node.roles.iter().any(|r| r.can_contain_data);
        if !data || is_search_node(node) {
            continue;
        }
        if deciders
            .should_auto_expand_to_node(index, node, round)?
            .kind()
            != Kind::No
        {
            matching = matching.saturating_add(1);
        }
    }
    let max = max.min(matching.saturating_sub(1));
    let wanted = matching.saturating_sub(1);
    let wanted = if wanted < min {
        min
    } else if wanted > max {
        max
    } else {
        wanted
    };
    Ok((wanted >= min && wanted <= max).then_some(wanted))
}

/// `AutoExpandReplicas.parse` and `AutoExpandSearchReplicas.parse`: `false` (or no value) turns it off;
/// otherwise `min-max`, `max` possibly `all`.
fn parse_range(
    key: &'static str,
    value: Option<&str>,
) -> Result<Option<(i32, i32)>, AllocationError> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value == "false" {
        return Ok(None);
    }
    let bad = || {
        let dash = value
            .find('-')
            .map_or(-1, |d| i64::try_from(d).unwrap_or(i64::MAX));
        AllocationError::setting(
            key,
            format!("failed to parse [{key}] from value: [{value}] at index {dash}"),
        )
    };
    let (min, max) = value.split_once('-').ok_or_else(bad)?;
    let min: i32 = min.parse().map_err(|_| bad())?;
    let max: i32 = if max == "all" {
        i32::MAX
    } else {
        max.parse().map_err(|_| bad())?
    };
    Ok(Some((min, max)))
}
