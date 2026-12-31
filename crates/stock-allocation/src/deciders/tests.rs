use std::rc::Rc;
use std::sync::Arc;

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::routing::recovery::RecoverySource;
use oss_stock_cluster_state::wire::settings::SettingValue;

use super::*;
use crate::allocation::DebugMode;
use crate::delay::DelayClock;
use crate::error::AllocationError;
use crate::nodes::RoutingNodes;
use crate::testkit::{decided, shard};

/// Copy `pos` of shard 0 of index "i" in `state`.
fn copy(state: &ClusterState, pos: usize) -> Copy {
    let routing = state
        .routing_table
        .indices
        .get("i")
        .unwrap()
        .shards
        .get(&0)
        .unwrap()
        .shards[pos]
        .clone();
    Copy {
        shard: shard(state, "i", 0),
        routing,
        unassigned_nanos: 0,
    }
}

fn set_index(state: &mut ClusterState, key: &str, value: &str) {
    let mut index = state.metadata.indices.get("i").unwrap().as_ref().clone();
    index
        .settings
        .0
        .insert(key.to_owned(), SettingValue::String(value.to_owned()));
    state.metadata.indices.insert("i".into(), Arc::new(index));
}

#[test]
fn excluding_yes_keeps_only_the_other_answers_and_ignored_nodes_say_no() {
    let state = decided("cluster_filters");
    let nodes = RoutingNodes::new(&state, &DelayClock::new(), 0).unwrap();
    let deciders = Deciders::stock();
    let mut round = RoutingAllocation::new(&nodes, &state, &Default::default(), 7);
    assert_eq!(round.nanos(), 7);
    assert!(std::ptr::eq(round.state(), &state));
    round.set_debug(DebugMode::ExcludeYes);
    let unassigned = copy(&state, 2);
    let n2 = nodes.node("n2").unwrap();
    let answer = deciders.can_allocate_on(&unassigned, n2, &round).unwrap();
    assert_eq!(answer.kind(), Kind::No);
    assert!(answer.parts().iter().all(|d| d.kind() != Kind::Yes));
    let n4 = nodes.node("n4").unwrap();
    assert_eq!(
        deciders.can_allocate_on(&unassigned, n4, &round).unwrap(),
        Decision::Multi(Vec::new())
    );
    round.ignore_shard_for_node(&unassigned.shard, "n4");
    round.ignore_shard_for_node(&unassigned.shard, "n1");
    assert!(round.ignores(&unassigned.shard, "n4") && !round.ignores(&unassigned.shard, "n3"));
    assert_eq!(
        deciders.can_allocate_on(&unassigned, n4, &round).unwrap(),
        Decision::NO
    );
    let n1 = nodes.node("n1").unwrap();
    assert_eq!(
        deciders.can_remain(&copy(&state, 0), n1, &round).unwrap(),
        Decision::NO
    );
}

#[test]
fn a_shrunken_index_starts_only_where_its_initial_recovery_filter_says() {
    let mut state = decided("no_settings");
    set_index(
        &mut state,
        "index.routing.allocation.initial_recovery._id",
        "n4",
    );
    let nodes = RoutingNodes::new(&state, &DelayClock::new(), 0).unwrap();
    let mut round = RoutingAllocation::new(&nodes, &state, &Default::default(), 0);
    round.set_debug(DebugMode::On);
    let mut shrunk = copy(&state, 2);
    shrunk.routing.recovery_source = Some(RecoverySource::LocalShards);
    let no = filter::Filter
        .can_allocate_on(&shrunk, nodes.node("n3").unwrap(), &round)
        .unwrap();
    assert_eq!(
        no.explanation(),
        Some(
            "initial allocation of the shrunken index is only allowed on nodes [_id:\"n4\"] that hold a copy of every shard in the index"
        )
    );
    let yes = filter::Filter
        .can_allocate_on(&shrunk, nodes.node("n4").unwrap(), &round)
        .unwrap();
    assert_eq!(yes.kind(), Kind::Yes);
    // The filter binds only an unassigned copy recovering from local shards.
    let fresh = copy(&state, 2);
    assert!(fresh.unassigned());
    let any = filter::Filter
        .can_allocate_on(&fresh, nodes.node("n3").unwrap(), &round)
        .unwrap();
    assert_eq!(any.kind(), Kind::Yes);
}

#[test]
fn index_include_filters_refuse_other_nodes() {
    let mut state = decided("no_settings");
    set_index(&mut state, "index.routing.allocation.include.zone", "c");
    let nodes = RoutingNodes::new(&state, &DelayClock::new(), 0).unwrap();
    let mut round = RoutingAllocation::new(&nodes, &state, &Default::default(), 0);
    round.set_debug(DebugMode::On);
    let no = filter::Filter
        .can_remain(&copy(&state, 0), nodes.node("n1").unwrap(), &round)
        .unwrap();
    assert_eq!(
        no.explanation(),
        Some(
            "node does not match index setting [index.routing.allocation.include] filters [zone:\"c\"]"
        )
    );
}

#[test]
fn a_bad_retry_limit_fails_and_the_default_is_five() {
    let mut state = decided("max_retry");
    let nodes = RoutingNodes::new(&state, &DelayClock::new(), 0).unwrap();
    let failed = copy(&state, 0);
    {
        let round = RoutingAllocation::new(&nodes, &state, &Default::default(), 0);
        assert_eq!(
            max_retry::MaxRetry.can_allocate(&failed, &round).unwrap(),
            Decision::YES
        );
    }
    set_index(&mut state, "index.allocation.max_retries", "-1");
    let round = RoutingAllocation::new(&nodes, &state, &Default::default(), 0);
    assert!(matches!(
        max_retry::MaxRetry.can_allocate(&failed, &round),
        Err(AllocationError::Setting { .. })
    ));
    let mut defaulted = decided("max_retry");
    let mut index = defaulted
        .metadata
        .indices
        .get("i")
        .unwrap()
        .as_ref()
        .clone();
    index.settings.0.remove("index.allocation.max_retries");
    defaulted
        .metadata
        .indices
        .insert("i".into(), Arc::new(index));
    let round = RoutingAllocation::new(&nodes, &defaulted, &Default::default(), 0);
    assert_eq!(
        max_retry::MaxRetry.can_allocate(&failed, &round).unwrap(),
        Decision::YES
    );
}

#[test]
fn a_search_replica_of_a_search_only_index_needs_no_primary() {
    let mut state = decided("replica_before_primary_active");
    set_index(&mut state, "index.blocks.search_only", "true");
    let nodes = RoutingNodes::new(&state, &DelayClock::new(), 0).unwrap();
    let round = RoutingAllocation::new(&nodes, &state, &Default::default(), 0);
    let mut search = copy(&state, 1);
    assert_eq!(
        replica_after_primary::ReplicaAfterPrimaryActive
            .can_allocate(&search, &round)
            .unwrap(),
        Decision::NO
    );
    search.routing.search_only = true;
    assert_eq!(
        replica_after_primary::ReplicaAfterPrimaryActive
            .can_allocate(&search, &round)
            .unwrap(),
        Decision::YES
    );
}

#[test]
fn a_missing_index_is_an_error_for_every_decider_that_reads_it() {
    let mut state = decided("awareness");
    let nodes = RoutingNodes::new(&state, &DelayClock::new(), 0).unwrap();
    let unassigned = copy(&state, 2);
    state.metadata.indices = Default::default();
    let round = RoutingAllocation::new(&nodes, &state, &Default::default(), 0);
    let n1 = nodes.node("n1").unwrap();
    assert!(matches!(
        Deciders::stock().can_allocate_on(&unassigned, n1, &round),
        Err(AllocationError::IndexNotFound { .. })
    ));
    assert!(
        awareness::Awareness
            .can_remain(&unassigned, n1, &round)
            .is_err()
    );
}

#[test]
fn a_decider_answers_always_for_what_it_does_not_judge() {
    struct Silent;
    impl Decider for Silent {}
    let state = decided("no_settings");
    let nodes = RoutingNodes::new(&state, &DelayClock::new(), 0).unwrap();
    let round = RoutingAllocation::new(&nodes, &state, &Default::default(), 0);
    let first = copy(&state, 0);
    let n1 = nodes.node("n1").unwrap();
    assert_eq!(
        Silent.can_allocate_on(&first, n1, &round).unwrap(),
        Decision::Always
    );
    assert_eq!(
        Silent.can_remain(&first, n1, &round).unwrap(),
        Decision::Always
    );
    assert_eq!(
        Silent.can_allocate(&first, &round).unwrap(),
        Decision::Always
    );
    let only = Deciders::new(vec![Box::new(Silent)]);
    assert_eq!(
        only.can_allocate(&first, &round).unwrap(),
        Decision::Multi(Vec::new())
    );
}

#[test]
fn same_host_takes_only_true_or_false() {
    let state = decided("no_settings");
    let nodes = RoutingNodes::new(&state, &DelayClock::new(), 0).unwrap();
    let unassigned = copy(&state, 2);
    let n4 = nodes.node("n4").unwrap();
    for (value, ok) in [("true", true), ("false", true), ("TRUE", false)] {
        let mut settings = oss_stock_cluster_state::wire::settings::Settings::default();
        settings.0.insert(
            "cluster.routing.allocation.same_shard.host".into(),
            SettingValue::String(value.into()),
        );
        let round = RoutingAllocation::new(&nodes, &state, &settings, 0);
        let answer = same_shard::SameShard.can_allocate_on(&unassigned, n4, &round);
        assert_eq!(answer.is_ok(), ok, "{value}");
    }
}

#[test]
fn index_filters_are_read_once_a_round_but_afresh_for_metadata_not_the_rounds() {
    let state = decided("no_settings");
    let nodes = RoutingNodes::new(&state, &DelayClock::new(), 0).unwrap();
    let round = RoutingAllocation::new(&nodes, &state, &Default::default(), 0);
    let n1 = nodes.node("n1").unwrap();
    let own = state.metadata.indices.get("i").unwrap().as_ref();
    let ask = |index| {
        filter::Filter
            .can_allocate_index_on(index, n1, &round)
            .unwrap()
            .kind()
    };
    assert_eq!(ask(own), Kind::Yes);
    let mut excluded = state.clone();
    set_index(
        &mut excluded,
        "index.routing.allocation.exclude._name",
        "n1",
    );
    let other = excluded.metadata.indices.get("i").unwrap().as_ref();
    assert_eq!(ask(other), Kind::No);
    assert_eq!(ask(own), Kind::Yes);
    assert!(Rc::ptr_eq(
        &round.index_filters(own),
        &round.index_filters(own)
    ));
    assert!(!Rc::ptr_eq(
        &round.index_filters(other),
        &round.index_filters(other)
    ));
}
