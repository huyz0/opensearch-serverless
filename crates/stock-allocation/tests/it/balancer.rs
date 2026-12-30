//! Differential tests of the balanced allocator: every round Java
//! 3.10.0's `AllocationService` with its deciders and balanced allocator
//! recorded (`tests/fixtures/balancer.txt`) gives the same next state
//! here, up to the allocation ids a round draws and the wall clock.

use oss_stock_allocation::{AllocationError, AllocationService, Clock, DelayClock};
use oss_stock_cluster_state::wire::settings::Settings;

use crate::recorded::{differences, run_with};
use crate::support::{cases_in, host, known_ids, normalized};

fn cases() -> Vec<crate::support::Case> {
    cases_in(include_str!("../fixtures/balancer.txt"))
}

#[test]
fn every_recorded_balancer_round_makes_javas_next_state() {
    let cases = cases();
    assert!(cases.len() >= 265, "fixtures missing");
    let service = AllocationService::without_gateway(Settings::default());
    let failures = differences(&cases, |c| run_with(&service, c));
    assert!(
        failures.is_empty(),
        "{} of {} differ:\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n")
    );
}

#[test]
fn the_recorded_reroutes_place_move_and_balance() {
    // Cases that changed nothing in Java could not catch a balancer that
    // does nothing; most rounds must move something.
    let cases = cases();
    let moved = cases
        .iter()
        .filter(|c| c.op == "reroute")
        .filter(|c| {
            let known = known_ids(&c.before);
            normalized(&c.before, &known, c.millis) != normalized(&c.after, &known, c.millis)
        })
        .count();
    assert!(moved >= 40, "only {moved} reroutes moved anything");
}

pub fn before(name: &str) -> oss_stock_cluster_state::ClusterState {
    cases()
        .into_iter()
        .find(|c| c.name == name)
        .unwrap_or_else(|| panic!("no case {name}"))
        .before
}

fn set_index(
    state: &mut oss_stock_cluster_state::ClusterState,
    index: &str,
    key: &str,
    value: &str,
) {
    use oss_stock_cluster_state::wire::settings::SettingValue;
    let meta = state.metadata.indices.make_mut(index).unwrap();
    meta.settings
        .0
        .insert(key.into(), SettingValue::String(value.into()));
}

fn reroute(
    state: &oss_stock_cluster_state::ClusterState,
) -> Result<oss_stock_allocation::Outcome, AllocationError> {
    let delays = DelayClock::new();
    let clock = Clock {
        nanos: 1_000_000_000_000,
        millis: 1_700_000_000_000,
    };
    AllocationService::default().reroute(state, &mut host(&delays, &clock))
}

fn replicas_after(state: &oss_stock_cluster_state::ClusterState) -> (String, usize) {
    let after = reroute(state).unwrap().state.unwrap();
    let index = after.metadata.indices.get("i").unwrap();
    let setting = index
        .settings
        .get("index.number_of_replicas")
        .unwrap()
        .to_owned();
    let copies = after
        .routing_table
        .indices
        .get("i")
        .unwrap()
        .shards
        .get(&0)
        .unwrap();
    (setting, copies.shards.iter().filter(|c| !c.primary).count())
}

#[test]
fn auto_expand_sets_the_replica_count_its_range_calls_for() {
    // Three data nodes, one replica: 0-1 and 1-1 agree, 0-all wants two,
    // 0-0 none; 3-4 cannot be met by three nodes, so it asks for nothing.
    for (range, replicas) in [
        ("0-1", 1),
        ("1-1", 1),
        ("false", 1),
        ("3-4", 1),
        ("0-all", 2),
        ("0-0", 0),
    ] {
        let mut state = before("new_index_r0");
        set_index(&mut state, "i", "index.auto_expand_replicas", range);
        assert_eq!(
            replicas_after(&state),
            (replicas.to_string(), replicas),
            "{range}"
        );
    }
    // A closed index and a search-only index are left alone.
    let mut state = before("new_index_r0");
    set_index(&mut state, "i", "index.auto_expand_replicas", "0-all");
    let mut closed = state.clone();
    closed.metadata.indices.make_mut("i").unwrap().state = 1;
    assert_eq!(replicas_after(&closed), ("1".to_owned(), 1));
    let mut search_only = state.clone();
    set_index(&mut search_only, "i", "index.blocks.search_only", "true");
    assert_eq!(replicas_after(&search_only), ("1".to_owned(), 1));
    for bad in ["x", "a-2", "1-b"] {
        let mut state = before("new_index_r0");
        set_index(&mut state, "i", "index.auto_expand_replicas", bad);
        assert!(
            matches!(reroute(&state), Err(AllocationError::Setting { ref message, .. }) if message.starts_with("failed to parse [index.auto_expand_replicas]")),
            "{bad}"
        );
    }
    let mut dashless = before("new_index_r0");
    set_index(&mut dashless, "i", "index.auto_expand_replicas", "x");
    let err = reroute(&dashless).unwrap_err().to_string();
    assert!(err.contains("from value: [x] at index -1"), "{err}");
}

#[test]
fn auto_expand_shrinks_shard_by_shard_until_one_has_no_replica() {
    // Java takes shard 0's count and stops at the first shard without a
    // replica, so shards after it keep theirs.
    let mut state = before("new_index_r0");
    set_index(&mut state, "i", "index.auto_expand_replicas", "0-0");
    let table = state.routing_table.indices.make_mut("i").unwrap();
    let mut shard = table.shards.get(&1).unwrap().clone();
    shard.shards.retain(|c| c.primary);
    table.shards.insert(1, shard);
    let after = reroute(&state).unwrap().state.unwrap();
    let copies = |id: i32| {
        let table = after.routing_table.indices.get("i").unwrap();
        table.shards.get(&id).unwrap().shards.len()
    };
    assert_eq!((copies(0), copies(1), copies(2)), (1, 1, 2));
    let mut upside_down = before("new_index_r0");
    set_index(&mut upside_down, "i", "index.auto_expand_replicas", "3-1");
    let err = reroute(&upside_down).unwrap_err().to_string();
    assert!(
        err.contains("minReplicas must be =< maxReplicas but wasn't 3 > 1"),
        "{err}"
    );
    let mut search = before("new_index_r0");
    set_index(&mut search, "i", "index.auto_expand_search_replicas", "2-1");
    let err = reroute(&search).unwrap_err().to_string();
    assert!(
        err.contains("minSearchReplicas must be =< maxSearchReplicas but wasn't 2 > 1"),
        "{err}"
    );
}

#[test]
fn auto_expand_alone_adapts_without_a_round() {
    let delays = DelayClock::new();
    let clock = Clock {
        nanos: 1_000_000_000_000,
        millis: 1_700_000_000_000,
    };
    let service = AllocationService::default();
    let mut state = before("new_index_r0");
    let none = service.adapt_auto_expand_replicas(&state, &delays, &clock);
    assert!(none.unwrap().is_none());
    set_index(&mut state, "i", "index.auto_expand_replicas", "0-all");
    let adapted = service.adapt_auto_expand_replicas(&state, &delays, &clock);
    let adapted = adapted.unwrap().unwrap();
    let index = adapted.metadata.indices.get("i").unwrap();
    assert_eq!(index.settings.get("index.number_of_replicas"), Some("2"));
    let shard = adapted
        .routing_table
        .indices
        .get("i")
        .unwrap()
        .shards
        .get(&0)
        .unwrap();
    // A new replica, unassigned and placed by no round yet.
    assert_eq!(shard.shards.len(), 3);
    assert!(
        shard
            .shards
            .iter()
            .filter(|c| !c.primary)
            .all(|c| c.current_node_id.is_none())
    );
}

#[test]
fn reroutes_refuse_what_is_not_ported_or_inconsistent() {
    let mut remote = before("new_index_r0");
    set_index(&mut remote, "i", "index.store.type", "remote_snapshot");
    assert!(matches!(
        reroute(&remote),
        Err(AllocationError::Unsupported { .. })
    ));
    let mut dead = before("rebalance_new_nodes_r0");
    dead.nodes.nodes.remove("n2");
    let err = reroute(&dead).unwrap_err();
    assert!(
        err.to_string().contains("disassociate dead nodes first"),
        "{err}"
    );
    let mut bad = before("rebalance_new_nodes_r0");
    bad.metadata.persistent_settings.0.insert(
        "cluster.routing.allocation.balance.threshold".into(),
        oss_stock_cluster_state::wire::settings::SettingValue::String("-1".into()),
    );
    assert!(matches!(
        reroute(&bad),
        Err(AllocationError::Setting { .. })
    ));
}

#[test]
fn a_reroute_that_moves_nothing_returns_no_state() {
    let cases = cases();
    let still = cases
        .iter()
        .filter(|c| c.op == "reroute")
        .find(|c| {
            let known = known_ids(&c.before);
            normalized(&c.before, &known, c.millis) == normalized(&c.after, &known, c.millis)
        })
        .expect("a reroute Java left alone");
    assert!(
        reroute(&still.before).unwrap().state.is_none(),
        "{}",
        still.name
    );
}

#[test]
fn auto_expand_search_replicas_out_of_step_is_refused() {
    let mut state = before("new_index_r0");
    let mut n3 = state.nodes.nodes.remove("n3").unwrap();
    n3.roles = vec![oss_transport::node::NodeRole {
        name: "search".into(),
        abbreviation: "s".into(),
        can_contain_data: true,
    }];
    state.nodes.nodes.insert("n3".into(), n3);
    for agreeing in ["0-0", "2-all", "false"] {
        let mut state = state.clone();
        set_index(
            &mut state,
            "i",
            "index.auto_expand_search_replicas",
            agreeing,
        );
        assert!(reroute(&state).is_ok(), "{agreeing}");
    }
    set_index(
        &mut state,
        "i",
        "index.auto_expand_search_replicas",
        "0-all",
    );
    let err = reroute(&state).unwrap_err();
    assert!(
        err.to_string()
            .contains("[i] would go from 0 to 1 search replicas"),
        "{err}"
    );
    set_index(&mut state, "i", "index.auto_expand_search_replicas", "0");
    assert!(matches!(
        reroute(&state),
        Err(AllocationError::Setting { .. })
    ));
}

#[test]
fn a_replica_whose_node_left_waits_for_its_store_fetch_unless_the_gateway_is_left_out() {
    // A replica whose node left is the replica allocator's: its stores are asked for.
    let failed = before("after_node_left_r0");
    let outcome = reroute(&failed).unwrap();
    assert!(!outcome.fetches.is_empty());
    assert!(
        outcome
            .fetches
            .iter()
            .all(|f| f.kind == oss_stock_allocation::FetchKind::Store)
    );
    let delays = DelayClock::new();
    let clock = Clock {
        nanos: 1_000_000_000_000,
        millis: 1_700_000_000_000,
    };
    let left_out = AllocationService::without_gateway(Settings::default())
        .reroute(&failed, &mut host(&delays, &clock))
        .unwrap();
    assert!(left_out.fetches.is_empty());
}
