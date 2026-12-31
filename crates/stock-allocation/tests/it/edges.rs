//! Refusals, rounds that change nothing, and delays carried from round to
//! round.

use oss_stock_allocation::{
    AllocationError, AllocationService, Clock, CopyRef, DelayClock, FailedShard, StaleShard,
    delayed_unassigned_count, next_delayed_allocation,
};
use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::wire::settings::{SettingValue, Settings};

use crate::support::{Case, cases, host, node_of, shard};

fn case(name: &str) -> Case {
    cases().into_iter().find(|c| c.name == name).unwrap()
}

const CLOCK: Clock = Clock {
    nanos: 5_000_000_000,
    millis: 1_700_000_000_000,
};

fn set(settings: &mut Settings, key: &str, value: &str) {
    settings
        .0
        .insert(key.to_owned(), SettingValue::String(value.to_owned()));
}

#[test]
fn empty_rounds_change_nothing() {
    let state = case("start_replica").before;
    let service = AllocationService::routing_only(Settings::default());
    let delays = DelayClock::new();
    let started = service
        .apply_started_shards(&state, &[], &mut host(&delays, &CLOCK))
        .unwrap();
    assert!(started.state.is_none());
    let failed = service
        .apply_failed_shards(&state, &[], &[], &mut host(&delays, &CLOCK))
        .unwrap();
    assert!(failed.state.is_none() && failed.delays.is_empty());
    let dead = service
        .disassociate_dead_nodes(&state, &mut host(&delays, &CLOCK))
        .unwrap();
    assert!(dead.state.is_none());
}

#[test]
fn starting_what_is_not_initializing_is_refused() {
    let state = case("start_replica").before;
    let service = AllocationService::routing_only(Settings::default());
    let s = shard(&state, "i", "0");
    for id in ["p0", "nobody"] {
        let refused = service.apply_started_shards(
            &state,
            &[CopyRef {
                shard: s.clone(),
                allocation_id: id.into(),
            }],
            &mut host(&DelayClock::new(), &CLOCK),
        );
        let err = refused.unwrap_err();
        assert!(
            matches!(err, AllocationError::NotInitializing { .. }),
            "{err}"
        );
        assert!(err.to_string().contains("[i][0]"), "{err}");
    }
}

#[test]
fn copies_of_unknown_indices_are_refused() {
    let state = case("fail_replica_stale").before;
    let service = AllocationService::routing_only(Settings::default());
    let mut s = shard(&state, "i", "0");
    s.index.uuid = "not-this-one".into();
    let failed = FailedShard {
        copy: CopyRef {
            shard: s.clone(),
            allocation_id: "r1".into(),
        },
        message: "m".into(),
        failure: None,
        mark_as_stale: false,
        node: "n1".into(),
    };
    let refused = service.apply_failed_shards(
        &state,
        &[failed],
        &[],
        &mut host(&DelayClock::new(), &CLOCK),
    );
    assert_eq!(refused.unwrap_err().to_string(), "no such index [i]");
    let stale = StaleShard {
        shard: s,
        allocation_id: "x".into(),
    };
    assert!(
        service
            .apply_failed_shards(&state, &[], &[stale], &mut host(&DelayClock::new(), &CLOCK))
            .is_err()
    );
}

#[test]
fn a_cluster_migrating_to_a_remote_store_is_refused() {
    let mut state = case("dead_node_promotes_and_delays").before;
    set(
        &mut state.metadata.persistent_settings,
        "cluster.remote_store.compatibility_mode",
        "mixed",
    );
    set(
        &mut state.metadata.persistent_settings,
        "cluster.migration.direction",
        "remote_store",
    );
    let refused = AllocationService::routing_only(Settings::default())
        .disassociate_dead_nodes(&state, &mut host(&DelayClock::new(), &CLOCK));
    let err = refused.unwrap_err();
    assert!(matches!(err, AllocationError::Unsupported { .. }));
    assert!(
        err.to_string().starts_with("allocation while migrating"),
        "{err}"
    );
}

#[test]
fn a_bad_timeout_fails_the_round() {
    let mut state = case("dead_node_promotes_and_delays").before;
    set(
        &mut state.metadata.transient_settings,
        "cluster.routing.allocation.unassigned.node_left.delayed_timeout",
        "1.5m",
    );
    let refused = AllocationService::routing_only(Settings::default())
        .disassociate_dead_nodes(&state, &mut host(&DelayClock::new(), &CLOCK));
    assert!(matches!(refused, Err(AllocationError::Setting { .. })));
}

#[test]
fn node_settings_sit_under_the_clusters() {
    let state = case("dead_node_promotes_and_delays").before;
    let mut node = Settings::default();
    set(
        &mut node,
        "cluster.routing.allocation.unassigned.node_left.delayed_timeout",
        "0s",
    );
    let outcome = AllocationService::routing_only(node)
        .disassociate_dead_nodes(&state, &mut host(&DelayClock::new(), &CLOCK))
        .unwrap();
    assert_eq!(delayed_unassigned_count(&outcome.state.unwrap()), 0);
}

fn delayed(state: &ClusterState) -> Vec<bool> {
    state
        .routing_table
        .indices
        .iter()
        .flat_map(|(_, t)| t.shards.iter())
        .flat_map(|(_, s)| s.shards.iter())
        .filter_map(|c| {
            c.unassigned_info
                .as_ref()
                .filter(|_| c.current_node_id.is_none())
        })
        .map(|i| i.delayed)
        .collect()
}

#[test]
fn a_delay_runs_on_the_clock_kept_between_rounds() {
    let service = AllocationService::routing_only(Settings::default());
    let state = case("dead_node_promotes_and_delays").before;
    let left = service
        .disassociate_dead_nodes(&state, &mut host(&DelayClock::new(), &CLOCK))
        .unwrap();
    let after = left.state.unwrap();
    assert_eq!(delayed_unassigned_count(&after), 2);
    assert_eq!(left.delays.len(), 2);
    let settings = Settings::default();
    const MINUTE: i64 = 60_000_000_000;
    const HALF: i64 = 30_000_000_000;
    assert_eq!(
        next_delayed_allocation(&after, &settings, &left.delays, 0, CLOCK.nanos).unwrap(),
        Some(MINUTE)
    );
    let half = CLOCK.nanos.saturating_add(HALF);
    assert_eq!(
        next_delayed_allocation(&after, &settings, &left.delays, 0, half).unwrap(),
        Some(HALF)
    );
    // Without the clock, a reader starts the delay again when it read the state.
    assert_eq!(
        next_delayed_allocation(&after, &settings, &DelayClock::new(), half, half).unwrap(),
        Some(MINUTE)
    );
    // A clock read from the state at `half` keeps that time across rounds.
    let read = DelayClock::read(&after, half).unwrap();
    assert_eq!(read.len(), 2);
    let later = half.saturating_add(HALF);
    assert_eq!(
        next_delayed_allocation(&after, &settings, &read, later, later).unwrap(),
        Some(HALF)
    );
    let mut broken = after.clone();
    let table = broken.routing_table.indices.make_mut("j").unwrap();
    let mut copies = table.shards.remove(&0).unwrap();
    let assigned = copies
        .shards
        .iter()
        .find(|c| c.current_node_id.is_some())
        .unwrap()
        .clone();
    copies.shards.push(assigned);
    table.shards.insert(0, copies);
    assert!(matches!(
        DelayClock::read(&broken, half),
        Err(AllocationError::Inconsistent { .. })
    ));

    // A later round past the minute clears both markers; another failure triggers it.
    let s0 = shard(&after, "j", "0");
    let promoted = after
        .routing_table
        .indices
        .get("j")
        .unwrap()
        .shards
        .get(&0)
        .unwrap()
        .shards
        .iter()
        .find(|c| c.current_node_id.is_some())
        .and_then(|c| c.allocation_id.clone())
        .unwrap();
    let fail = FailedShard {
        copy: CopyRef {
            shard: s0,
            allocation_id: promoted.id.clone(),
        },
        message: "late".into(),
        failure: None,
        mark_as_stale: false,
        node: node_of(&after, &promoted.id).unwrap(),
    };
    let early = Clock {
        nanos: half,
        millis: CLOCK.millis,
    };
    let still = service
        .apply_failed_shards(
            &after,
            std::slice::from_ref(&fail),
            &[],
            &mut host(&left.delays, &early),
        )
        .unwrap();
    assert_eq!(
        delayed(&still.state.unwrap())
            .iter()
            .filter(|d| **d)
            .count(),
        2
    );
    let late = Clock {
        nanos: CLOCK.nanos.saturating_add(MINUTE),
        millis: CLOCK.millis,
    };
    let cleared = service
        .apply_failed_shards(&after, &[fail], &[], &mut host(&left.delays, &late))
        .unwrap();
    let next = cleared.state.unwrap();
    assert!(delayed(&next).iter().all(|d| !d));
    assert_eq!(
        next_delayed_allocation(&next, &settings, &cleared.delays, 0, late.nanos).unwrap(),
        None
    );
}

#[test]
fn a_delayed_copy_of_an_unknown_index_is_refused() {
    let service = AllocationService::routing_only(Settings::default());
    let state = case("dead_node_promotes_and_delays").before;
    let mut after = service
        .disassociate_dead_nodes(&state, &mut host(&DelayClock::new(), &CLOCK))
        .unwrap()
        .state
        .unwrap();
    after.metadata.indices.remove("j");
    let refused = next_delayed_allocation(&after, &Settings::default(), &DelayClock::new(), 0, 0);
    assert!(matches!(
        refused,
        Err(AllocationError::IndexNotFound { .. })
    ));
}
