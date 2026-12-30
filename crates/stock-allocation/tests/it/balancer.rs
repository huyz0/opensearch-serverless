//! Differential tests of the balanced allocator: every round Java
//! 3.10.0's `AllocationService` with its deciders and balanced allocator
//! recorded (`tests/fixtures/balancer.txt`) gives the same next state
//! here, up to the allocation ids a round draws and the wall clock.

use oss_stock_allocation::{AllocationError, AllocationService, Clock, DelayClock};
use oss_stock_cluster_state::routing::recovery::RecoverySource;
use oss_stock_cluster_state::wire::settings::Settings;

use crate::recorded::{differences, run_with};
use crate::support::{cases_in, host, known_ids, normalized};

fn cases() -> Vec<crate::support::Case> {
    cases_in(include_str!("../fixtures/balancer.txt"))
}

#[test]
fn every_recorded_balancer_round_makes_javas_next_state() {
    let cases = cases();
    assert!(cases.len() >= 190, "fixtures missing");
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

fn before(name: &str) -> oss_stock_cluster_state::ClusterState {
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

#[test]
fn auto_expand_in_step_reroutes_and_out_of_step_is_refused() {
    // Three data nodes, one replica: 0-1 and 1-1 agree, 0-all wants two.
    // 3-4 cannot be met by three nodes, so it asks for nothing.
    for agreeing in ["0-1", "1-1", "false", "3-4"] {
        let mut state = before("new_index_r0");
        set_index(&mut state, "i", "index.auto_expand_replicas", agreeing);
        assert!(reroute(&state).unwrap().state.is_some(), "{agreeing}");
    }
    let mut state = before("new_index_r0");
    set_index(&mut state, "i", "index.auto_expand_replicas", "0-all");
    let err = reroute(&state).unwrap_err();
    assert!(
        err.to_string()
            .contains("[i] would go from 1 to 2 replicas"),
        "{err}"
    );
    let mut fewer = before("new_index_r0");
    set_index(&mut fewer, "i", "index.auto_expand_replicas", "0-0");
    let err = reroute(&fewer).unwrap_err();
    assert!(
        err.to_string()
            .contains("[i] would go from 1 to 0 replicas"),
        "{err}"
    );
    // A closed index and a search-only index are left alone.
    let mut closed = state.clone();
    closed.metadata.indices.make_mut("i").unwrap().state = 1;
    assert!(reroute(&closed).is_ok());
    let mut search_only = state.clone();
    set_index(&mut search_only, "i", "index.blocks.search_only", "true");
    assert!(reroute(&search_only).is_ok());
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
fn copies_the_gateway_would_place_are_refused_unless_it_is_left_out() {
    let gateway = |state: &oss_stock_cluster_state::ClusterState| match reroute(state) {
        Err(AllocationError::Unsupported { what, detail }) => {
            assert_eq!(what, "gateway allocation");
            detail
        }
        other => panic!("{other:?}"),
    };
    // A replica whose node left is the replica allocator's.
    let failed = before("after_node_left_r0");
    assert!(gateway(&failed).ends_with("replica needs the gateway allocators"));
    let delays = DelayClock::new();
    let clock = Clock {
        nanos: 1_000_000_000_000,
        millis: 1_700_000_000_000,
    };
    assert!(
        AllocationService::without_gateway(Settings::default())
            .reroute(&failed, &mut host(&delays, &clock))
            .is_ok()
    );
    // A primary recovering from its own store is the primary allocator's.
    let mut stored = before("new_index_r0");
    let table = stored.routing_table.indices.make_mut("i").unwrap();
    let mut shard = table.shards.remove(&0).unwrap();
    let copy = shard.shards.iter_mut().find(|c| c.primary).unwrap();
    copy.recovery_source = Some(RecoverySource::ExistingStore {
        bootstrap_new_history_uuid: false,
    });
    table.shards.insert(0, shard);
    assert_eq!(
        gateway(&stored),
        "[i][0] primary needs the gateway allocators"
    );
}
