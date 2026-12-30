//! Settings a decider cannot read fail the question with Java's message,
//! and the paths no recording reaches.

use std::sync::Arc;

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::wire::settings::{SettingValue, Settings};

use super::*;
use crate::delay::DelayClock;
use crate::error::AllocationError;
use crate::nodes::RoutingNodes;
use crate::testkit::{decided, shard};

fn copy_of(state: &ClusterState, index: &str, id: i32, pos: usize) -> Copy {
    let routing = state
        .routing_table
        .indices
        .get(index)
        .unwrap()
        .shards
        .get(&id)
        .unwrap()
        .shards[pos]
        .clone();
    Copy {
        shard: shard(state, index, id),
        routing,
        unassigned_nanos: 0,
    }
}

fn settings(pairs: &[(&str, &str)]) -> Settings {
    let mut s = Settings::default();
    for (k, v) in pairs {
        s.0.insert((*k).to_owned(), SettingValue::String((*v).to_owned()));
    }
    s
}

fn with_index_setting(
    mut state: ClusterState,
    index: &str,
    key: &str,
    value: &str,
) -> ClusterState {
    let mut meta = state.metadata.indices.get(index).unwrap().as_ref().clone();
    meta.settings
        .0
        .insert(key.to_owned(), SettingValue::String(value.to_owned()));
    state.metadata.indices.insert(index.into(), Arc::new(meta));
    state
}

/// A question asked of a round.
type Ask<'c> = dyn Fn(&RoutingAllocation<'_>) -> Answer + 'c;

fn is_setting_error(answer: Answer, key: &str) -> bool {
    matches!(answer, Err(AllocationError::Setting { key: k, .. }) if k == key)
}

#[test]
fn bad_cluster_settings_fail_the_question() {
    let state = decided("no_settings");
    let nodes = RoutingNodes::new(&state, &DelayClock::new(), 0).unwrap();
    let unassigned = copy_of(&state, "i", 0, 2);
    let n4 = nodes.node("n4").unwrap();
    let cases: Vec<(&str, &str, Box<Ask<'_>>)> = vec![
        (
            "cluster.routing.allocation.allow_rebalance",
            "sometimes",
            Box::new(|r| cluster_rebalance::ClusterRebalance.can_rebalance(r)),
        ),
        (
            "cluster.routing.allocation.cluster_concurrent_rebalance",
            "-2",
            Box::new(|r| concurrent_rebalance::ConcurrentRebalance.can_rebalance(r)),
        ),
        (
            "cluster.routing.allocation.node_concurrent_recoveries",
            "x",
            Box::new(|r| throttling::Throttling.can_move_away(&unassigned, r)),
        ),
        (
            "cluster.routing.allocation.total_shards_per_node",
            "-5",
            Box::new(|r| shards_limit::ShardsLimit.can_allocate_on(&unassigned, n4, r)),
        ),
        (
            "cluster.routing.allocation.load_awareness.provisioned_capacity",
            "y",
            Box::new(|r| node_load::NodeLoad.can_allocate_on(&unassigned, n4, r)),
        ),
        (
            "cluster.routing.allocation.load_awareness.skew_factor",
            "z",
            Box::new(|r| node_load::NodeLoad.can_allocate_on(&unassigned, n4, r)),
        ),
        (
            "cluster.routing.allocation.load_awareness.skew_factor",
            "-3",
            Box::new(|r| node_load::NodeLoad.can_allocate_on(&unassigned, n4, r)),
        ),
        (
            "cluster.migration.direction",
            "sideways",
            Box::new(|r| {
                remote_store_migration::RemoteStoreMigration.can_allocate_on(&unassigned, n4, r)
            }),
        ),
        (
            "cluster.routing.allocation.enable",
            "some",
            Box::new(|r| enable::Enable.can_allocate(&unassigned, r)),
        ),
        (
            "cluster.routing.rebalance.enable",
            "some",
            Box::new(|r| enable::Enable.can_rebalance(r)),
        ),
    ];
    for (key, value, ask) in cases {
        let node_settings = settings(&[(key, value)]);
        let round = RoutingAllocation::new(&nodes, &state, &node_settings, 0);
        assert!(is_setting_error(ask(&round), key), "{key}={value}");
    }
    let node_settings = settings(&[
        (
            "cluster.routing.allocation.load_awareness.provisioned_capacity",
            "4",
        ),
        (
            "cluster.routing.allocation.load_awareness.allow_unassigned_primaries",
            "maybe",
        ),
    ]);
    let round = RoutingAllocation::new(&nodes, &state, &node_settings, 0);
    assert!(is_setting_error(
        node_load::NodeLoad.can_allocate_on(&unassigned, n4, &round),
        "cluster.routing.allocation.load_awareness.allow_unassigned_primaries"
    ));
}

#[test]
fn a_disabled_load_awareness_and_index_rebalance_settings_answer_yes() {
    let state = with_index_setting(
        decided("no_settings"),
        "i",
        "index.routing.rebalance.enable",
        "all",
    );
    let nodes = RoutingNodes::new(&state, &DelayClock::new(), 0).unwrap();
    let node_settings = settings(&[
        (
            "cluster.routing.allocation.load_awareness.provisioned_capacity",
            "4",
        ),
        (
            "cluster.routing.allocation.load_awareness.skew_factor",
            "-1",
        ),
        ("cluster.routing.rebalance.enable", "none"),
    ]);
    let round = RoutingAllocation::new(&nodes, &state, &node_settings, 0);
    let unassigned = copy_of(&state, "i", 0, 2);
    assert_eq!(
        node_load::NodeLoad
            .can_allocate_on(&unassigned, nodes.node("n4").unwrap(), &round)
            .unwrap(),
        Decision::YES
    );
    assert_eq!(enable::Enable.can_rebalance(&round).unwrap(), Decision::YES);
    let bad = with_index_setting(
        state.clone(),
        "i",
        "index.routing.allocation.total_shards_per_node",
        "q",
    );
    let round = RoutingAllocation::new(&nodes, &bad, &Settings::default(), 0);
    assert!(is_setting_error(
        shards_limit::ShardsLimit.can_allocate_on(&unassigned, nodes.node("n4").unwrap(), &round),
        "index.routing.allocation.total_shards_per_node"
    ));
}

#[test]
fn a_replica_without_an_active_primary_cannot_move_away() {
    let state = decided("replica_before_primary_active");
    let nodes = RoutingNodes::new(&state, &DelayClock::new(), 0).unwrap();
    let mut replica = copy_of(&state, "i", 0, 1);
    replica.routing.current_node_id = Some("n2".into());
    let round = RoutingAllocation::new(&nodes, &state, &Settings::default(), 0);
    assert_eq!(
        throttling::Throttling
            .can_move_away(&replica, &round)
            .unwrap(),
        Decision::NO
    );
}

#[test]
fn a_split_that_does_not_divide_fails() {
    let state = decided("resize_split_two_to_four");
    let source = state.metadata.indices.get("src").unwrap();
    let mut odd = source.as_ref().clone();
    odd.routing_num_shards = 6;
    let nodes = RoutingNodes::new(&state, &DelayClock::new(), 0).unwrap();
    for (meta, target) in [(&odd, 4), (source.as_ref(), 3), (source.as_ref(), 4)] {
        let mut changed = state.clone();
        changed
            .metadata
            .indices
            .insert("src".into(), Arc::new(meta.clone()));
        let changed =
            with_index_setting(changed, "t", "index.number_of_shards", &target.to_string());
        let round = RoutingAllocation::new(&nodes, &changed, &Settings::default(), 0);
        let mut copy = copy_of(&state, "t", 3, 0);
        copy.shard.id = if target == 4 && meta.routing_num_shards == 8 {
            7
        } else {
            3
        };
        let answer = resize::Resize.can_allocate(&copy, &round);
        assert!(
            is_setting_error(answer, "index.number_of_shards"),
            "{target}"
        );
    }
}
