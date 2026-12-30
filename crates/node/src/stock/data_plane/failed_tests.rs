//! Tests of the failures the data plane keeps: each one names a copy of
//! one shard, as an allocation id names a copy only within its shard.

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::routing::shard::state;

use super::super::report::{FAILURE, STARTED};
use super::super::support::{INDEX, test_state};
use super::{calls, failed, plane, started as started_entry};

/// `state` with a restore named `name` of `INDEX`, its shard 0
/// initializing here under the held copy's allocation id `a0` with another
/// uuid, as two restores of one snapshot place it.
fn with_restore_of(mut state: ClusterState, name: &str) -> ClusterState {
    let restoring = test_state(0, "rust-1", &[(0, true, state::INITIALIZING, "a0")]);
    let mut index = std::sync::Arc::unwrap_or_clone(
        restoring.routing_table.indices.get(INDEX).unwrap().clone(),
    );
    index.index.name = name.to_owned();
    index.index.uuid = format!("{name}-uuid");
    state
        .routing_table
        .indices
        .insert_shared(name.to_owned(), index);
    state
}

#[test]
fn a_failure_is_kept_for_its_own_shard_never_for_another_index_sharing_its_allocation_id() {
    let (plane, engine, reporter) = plane();
    let held = test_state(20, "rust-1", &[(0, true, state::INITIALIZING, "a0")]);
    plane.apply(&held);
    assert_eq!(calls(&engine), vec!["open 0 true a0"]);
    assert_eq!(reporter.take()[0].1, STARTED);
    let started = test_state(21, "rust-1", &[(0, true, state::STARTED, "a0")]);
    // A restore of the same snapshot fails under the held copy's id.
    *engine.refuse.lock().unwrap() = Some("not under a root".to_owned());
    plane.apply(&with_restore_of(started.clone(), "outside"));
    assert_eq!(calls(&engine), vec!["open 0 true a0"]);
    let sent = reporter.take();
    assert_eq!((sent.len(), sent[0].1), (1, FAILURE));
    assert_eq!(failed(&sent[0].2).shard.index.name, "outside");
    // Deleted, its failure is forgotten while the held copy keeps the id.
    let mut deleted = started.clone();
    deleted.version = 22;
    plane.apply(&deleted);
    assert!(reporter.take().is_empty(), "no failure of a deleted index");
    // A third restore under the same id is opened, not failed as the second.
    *engine.refuse.lock().unwrap() = None;
    let mut third = with_restore_of(started, "bad");
    third.version = 23;
    plane.apply(&third);
    assert_eq!(calls(&engine), vec!["open 0 true a0"]);
    let sent = reporter.take();
    assert_eq!((sent.len(), sent[0].1), (1, STARTED));
    assert_eq!(started_entry(&sent[0].2).shard.index.name, "bad");
}
