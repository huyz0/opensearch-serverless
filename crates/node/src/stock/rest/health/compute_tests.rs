use std::path::Path;

use oss_stock_cluster_state::{ClusterState, WireCtx};
use oss_transport::version::WireVersion;

use super::*;

/// A recorded 3.10.0 state of the three-node set
/// (`crates/stock-cluster-state/tests/fixtures/README.md`).
#[allow(clippy::disallowed_methods, reason = "a test reads its fixture whole")]
pub(crate) fn recorded(version: u32) -> ClusterState {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../stock-cluster-state/tests/fixtures/3.10.0/three-nodes")
        .join(format!("state-{version}.bin"));
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let customs = oss_stock_cluster_state::customs::registry();
    ClusterState::from_bytes(&bytes, &WireCtx::new(WireVersion::SHELL, &customs).unwrap()).unwrap()
}

fn all(state: &ClusterState) -> Vec<String> {
    state.metadata.indices.keys().cloned().collect()
}

fn at(version: u32, level: Level) -> StateHealth {
    let state = recorded(version);
    health(&state, &all(&state), level)
}

fn index<'h>(h: &'h StateHealth, name: &str) -> &'h IndexHealth {
    h.indices.iter().find(|i| i.name == name).unwrap()
}

#[test]
fn started_copies_everywhere_are_green_at_one_hundred_percent() {
    let h = at(9, Level::Cluster);
    assert_eq!(h.status, Status::Green);
    assert_eq!((h.nodes, h.data_nodes, h.has_manager), (3, 3, true));
    assert_eq!(h.counts.active_primary, 2);
    assert_eq!(h.counts.active, 4);
    assert!((h.active_percent - 100.0).abs() < f64::EPSILON);
    assert!(h.indices.is_empty(), "the cluster level keeps no index");
}

#[test]
fn a_new_primary_still_initializing_is_yellow_and_the_percent_is_javas() {
    // State 16: `ro-000001` was just created, its primary initializing
    // from an empty store and its replica unassigned.
    let h = at(16, Level::Indices);
    assert_eq!(h.status, Status::Yellow);
    assert_eq!(index(&h, "ro-000001").status, Status::Yellow);
    assert_eq!(index(&h, "logs").status, Status::Green);
    // Java: (4 / 6) * 100, not 400 / 6.
    assert_eq!(h.active_percent.to_bits(), (4.0f64 / 6.0 * 100.0).to_bits());
    assert_eq!(
        super::super::super::json::double(h.active_percent),
        "66.66666666666666"
    );
}

#[test]
fn a_primary_that_failed_to_recover_is_red() {
    let h = at(30, Level::Shards);
    assert_eq!(h.status, Status::Red);
    let broken = index(&h, "broken");
    assert_eq!(broken.status, Status::Red);
    assert_eq!((broken.shards_wanted, broken.replicas_wanted), (1, 0));
    assert_eq!(broken.shards.len(), 1);
    assert!(!broken.shards[0].primary_active);
}

#[test]
fn relocating_copies_count_as_active() {
    let h = at(11, Level::Shards);
    assert_eq!(h.status, Status::Green);
    assert_eq!((h.counts.active, h.counts.relocating), (4, 1));
    assert_eq!(index(&h, "logs").shards.len(), 2);
}

#[test]
fn a_service_unavailable_block_is_red_and_no_shards_is_not_a_number() {
    // States 2 and 3: the cluster has not recovered its state yet.
    let h = at(2, Level::Cluster);
    assert_eq!(h.status, Status::Red);
    assert!(h.active_percent.is_nan());
}

#[test]
fn a_cluster_without_a_manager_says_so() {
    assert!(!at(50, Level::Cluster).has_manager);
}

#[test]
fn copies_left_on_a_departed_node_are_delayed() {
    let h = at(52, Level::Cluster);
    assert_eq!((h.nodes, h.data_nodes), (2, 2));
    assert_eq!((h.counts.unassigned, h.counts.delayed_unassigned), (4, 3));
}

/// State 9 with `logs` search-only and its primaries gone.
fn search_only_logs() -> oss_stock_cluster_state::ClusterState {
    let mut state = recorded(9);
    let logs = std::sync::Arc::unwrap_or_clone(state.metadata.indices.remove("logs").unwrap());
    let mut logs = logs;
    logs.settings.0.insert(
        SEARCH_ONLY.to_owned(),
        oss_stock_cluster_state::SettingValue::String("true".to_owned()),
    );
    state
        .metadata
        .indices
        .insert_shared("logs".to_owned(), logs);
    let mut routing =
        std::sync::Arc::unwrap_or_clone(state.routing_table.indices.remove("logs").unwrap());
    let ids: Vec<i32> = routing.shards.keys().copied().collect();
    let mut tables = oss_stock_cluster_state::Map::new();
    for id in ids {
        let mut table = routing.shards.get(&id).unwrap().clone();
        table.shards.retain(|s| !s.primary);
        tables.insert(id, table);
    }
    routing.shards = tables;
    state
        .routing_table
        .indices
        .insert_shared("logs".to_owned(), routing);
    state
}

#[test]
fn a_search_only_index_without_primaries_is_judged_by_its_replicas() {
    let state = search_only_logs();
    let h = health(&state, &all(&state), Level::Cluster);
    assert_eq!(
        h.status,
        Status::Green,
        "every replica active, no primary needed"
    );
    assert_eq!(h.counts.active_primary, 0);
}

#[test]
fn a_search_only_shard_without_a_primary_is_green_at_the_indices_level_only() {
    let mut state = search_only_logs();
    let mut routing =
        std::sync::Arc::unwrap_or_clone(state.routing_table.indices.remove("logs").unwrap());
    let mut table = routing.shards.remove(&0).unwrap();
    table.shards[0].state = oss_stock_cluster_state::routing::shard::state::INITIALIZING;
    routing.shards.insert(0, table);
    state
        .routing_table
        .indices
        .insert_shared("logs".to_owned(), routing);
    let status = |level| health(&state, &all(&state), level).status;
    // `ClusterStateHealth` judges search-only indices shard by shard at
    // the cluster level; `ClusterIndexHealth`'s indices-level path calls a
    // search-only shard with no primary green.
    assert_eq!(status(Level::Cluster), Status::Yellow);
    assert_eq!(status(Level::Shards), Status::Yellow);
    assert_eq!(status(Level::Indices), Status::Green);
}

#[test]
fn a_name_without_routing_is_skipped() {
    let state = recorded(9);
    let h = health(&state, &["nope".to_owned()], Level::Indices);
    assert_eq!(h.status, Status::Green);
    assert!(h.indices.is_empty());
}
