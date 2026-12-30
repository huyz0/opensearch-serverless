//! `AllocationService.adaptAutoExpandReplicas`: before a reroute, each
//! open index with `index.auto_expand_replicas` gets the replica count its
//! range and the nodes it may expand to call for, in its metadata and its
//! routing table, and the reroute runs on that state.
//!
//! Ported from `AllocationService.java` (`adaptAutoExpandReplicas`),
//! `AutoExpandReplicas.java` (`getAutoExpandReplicaChanges`,
//! `getDesiredNumberOfReplicas`), `RoutingTable.Builder.updateNumberOfReplicas`
//! and `IndexRoutingTable.Builder` (`addReplica`, `removeReplica`) at
//! 3.10.0. Search replicas (`AutoExpandSearchReplicas`) are not ported: a
//! round whose search replica count would change is refused.

use std::collections::HashMap;

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::map::Map;
use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_stock_cluster_state::routing::recovery::RecoverySource;
use oss_stock_cluster_state::routing::shard::{ShardRouting, state as routing_state};
use oss_stock_cluster_state::routing::{IndexRoutingTable, IndexShardRoutingTable};
use oss_stock_cluster_state::wire::settings::{SettingValue, Settings};

use crate::Clock;
use crate::allocation::{RoutingAllocation, is_search_node};
use crate::balancer::java_cmp;
use crate::deciders::Deciders;
use crate::decision::Kind;
use crate::delay::DelayClock;
use crate::error::AllocationError;
use crate::metadata_update::{NUMBER_OF_REPLICAS, put_all};
use crate::nodes::RoutingNodes;
use crate::unassigned::{plain_without_message, reason};

const AUTO_EXPAND: &str = "index.auto_expand_replicas";
const AUTO_EXPAND_SEARCH: &str = "index.auto_expand_search_replicas";
const NUMBER_OF_SEARCH_REPLICAS: &str = "index.number_of_search_replicas";

/// `adaptAutoExpandReplicas`: the state with every auto-expand change
/// made, or `None` when there is none.
///
/// # Errors
///
/// A decider's error, a range that does not parse, or
/// [`AllocationError::Unsupported`] for a search replica change.
pub(crate) fn adapt(
    state: &ClusterState,
    node_settings: &Settings,
    delays: &DelayClock,
    clock: &Clock,
) -> Result<Option<ClusterState>, AllocationError> {
    let enabled =
        |index: &IndexMetadata, key: &str| index.settings.get(key).is_some_and(|v| v != "false");
    if !state
        .metadata
        .indices
        .iter()
        .any(|(_, i)| enabled(i, AUTO_EXPAND) || enabled(i, AUTO_EXPAND_SEARCH))
    {
        return Ok(None);
    }
    let nodes = RoutingNodes::new(state, delays, clock.nanos)?;
    let round = RoutingAllocation::new(&nodes, state, node_settings, clock.nanos);
    let deciders = Deciders::stock();
    // ALLOC: one entry per index whose count changes.
    let mut changes: Vec<(String, i32)> = Vec::new();
    for (name, index) in state.metadata.indices.iter() {
        let Some(desired) = desired_replicas(index, &round, &deciders)? else {
            continue;
        };
        if desired != replica_count(index) {
            changes.push((name.clone(), desired));
        }
    }
    refuse_search_changes(&round)?;
    if changes.is_empty() {
        return Ok(None);
    }
    // ALLOC: one state, made only when a count changes.
    let mut next = state.clone();
    // ALLOC: one entry per index whose count changes.
    let mut updated: HashMap<String, IndexMetadata> = HashMap::new();
    for (name, wanted) in changes {
        let Some(old) = state.metadata.indices.get(&name) else {
            continue;
        };
        let current = writer_replicas(&next, &name);
        if let Some(table) = next.routing_table.indices.make_mut(&name) {
            if current < wanted {
                for _ in current..wanted {
                    edit_shards(table, |shard| {
                        // ALLOC: one new copy a shard per replica added.
                        shard.shards.push(added_replica(clock.millis));
                        true
                    });
                }
            } else {
                for _ in wanted..current {
                    remove_replica(table);
                }
            }
        }
        // `updateNumberOfReplicas` puts the index once, the settings
        // version bump puts it again.
        // ALLOC: one index's metadata.
        let mut index = old.as_ref().clone();
        index.settings.0.insert(
            NUMBER_OF_REPLICAS.to_owned(),
            SettingValue::String(wanted.to_string()),
        );
        index.version = index.version.saturating_add(1);
        index.settings_version = index.settings_version.saturating_add(1);
        updated.insert(name, index);
    }
    if let Some(metadata) = put_all(&state.metadata, updated) {
        next.metadata = metadata;
    }
    Ok(Some(next))
}

fn replica_count(index: &IndexMetadata) -> i32 {
    index
        .settings
        .get(NUMBER_OF_REPLICAS)
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

/// `shards().get(0).writerReplicas().size()`.
fn writer_replicas(state: &ClusterState, name: &str) -> i32 {
    let Some(shard) = state
        .routing_table
        .indices
        .get(name)
        .and_then(|t| t.shards.get(&0))
    else {
        return 0;
    };
    let count = shard
        .shards
        .iter()
        .filter(|c| !c.primary && !c.search_only)
        .count();
    i32::try_from(count).unwrap_or(i32::MAX)
}

/// `ShardRouting.newUnassigned(shard, false, PEER, new UnassignedInfo(REPLICA_ADDED, null))`.
fn added_replica(millis: i64) -> ShardRouting {
    ShardRouting {
        current_node_id: None,
        relocating_node_id: None,
        primary: false,
        search_only: false,
        state: routing_state::UNASSIGNED,
        recovery_source: Some(RecoverySource::Peer),
        unassigned_info: Some(plain_without_message(reason::REPLICA_ADDED, millis)),
        allocation_id: None,
        expected_shard_size: None,
    }
}

/// Applies `edit` to each shard in the order Java's map of them iterates
/// (ascending numbers) until it answers `false`.
fn edit_shards(
    table: &mut IndexRoutingTable,
    mut edit: impl FnMut(&mut IndexShardRoutingTable) -> bool,
) {
    // ALLOC: one entry per shard of the index.
    let mut shards: Vec<IndexShardRoutingTable> =
        table.shards.iter().map(|(_, s)| s.clone()).collect();
    shards.sort_by_key(|s| s.shard_id);
    for shard in &mut shards {
        if !edit(shard) {
            break;
        }
    }
    // ALLOC: one entry per shard of the index.
    let mut rebuilt = Map::new();
    for shard in shards {
        rebuilt.insert(shard.shard_id, shard);
    }
    table.shards = rebuilt;
}

/// `IndexRoutingTable.Builder.removeReplica`: from each shard in turn, an
/// unassigned replica if there is one, else the first replica; at the
/// first shard with no replica at all, Java stops.
fn remove_replica(table: &mut IndexRoutingTable) {
    edit_shards(table, |shard| {
        if !shard.shards.iter().any(|c| !c.primary) {
            return false;
        }
        let at = shard
            .shards
            .iter()
            .position(|c| !c.primary && c.current_node_id.is_none() && !c.search_only)
            .or_else(|| {
                shard
                    .shards
                    .iter()
                    .position(|c| !c.primary && !c.search_only)
            });
        if let Some(at) = at {
            shard.shards.remove(at);
        }
        true
    });
}

/// `getAutoExpandSearchReplicaChanges` as a guard: an open (or verified
/// closed) index whose range wants another search replica count is
/// refused.
fn refuse_search_changes(round: &RoutingAllocation<'_>) -> Result<(), AllocationError> {
    let deciders = Deciders::stock();
    let state = round.state();
    // ALLOC: one name per index.
    let mut names: Vec<&String> = state.metadata.indices.iter().map(|(n, _)| n).collect();
    names.sort_by(|a, b| java_cmp(a, b));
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
    if min > max {
        let (low, high) = if key == AUTO_EXPAND {
            ("minReplicas", "maxReplicas")
        } else {
            ("minSearchReplicas", "maxSearchReplicas")
        };
        return Err(AllocationError::setting(
            key,
            format!("[{key}] {low} must be =< {high} but wasn't {min} > {max}"),
        ));
    }
    Ok(Some((min, max)))
}
