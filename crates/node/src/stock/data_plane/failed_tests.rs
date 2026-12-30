//! Tests of the failures the data plane keeps: each one names a copy of
//! one shard, as an allocation id names a copy only within its shard.

use std::sync::{Arc, Mutex};

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::routing::shard::state;

use super::super::super::committed::Committed;
use super::super::engine::Engine;
use super::super::plan::Ledger;
use super::super::report::Reporter;
use super::super::report::{FAILURE, STARTED};
use super::super::support::{INDEX, test_state};
use super::super::support::{Recorder, Scripted};
use super::super::{DataPlane, Lost};
use super::{calls, eventually, failed, plane, started as started_entry};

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

#[test]
fn a_copy_lost_while_open_is_reported_failed_until_the_table_drops_it() {
    let (plane, engine, reporter) = plane();
    let held = test_state(20, "rust-1", &[(0, true, state::INITIALIZING, "a0")]);
    plane.apply(&held);
    assert_eq!(reporter.take()[0].1, STARTED);
    let started = test_state(21, "rust-1", &[(0, true, state::STARTED, "a0")]);
    plane.apply(&started);
    assert!(reporter.take().is_empty());
    let shard = plane.ledger().held().next().unwrap().shard.clone();
    assert!(!plane.record_lost(), "nothing lost");
    // A copy the ledger does not hold under that id is not reported.
    engine.lost.lock().unwrap().push(super::super::Lost {
        shard: shard.clone(),
        allocation_id: "another".to_owned(),
        reason: "gone".to_owned(),
    });
    assert!(!plane.record_lost());
    engine.lost.lock().unwrap().push(super::super::Lost {
        shard,
        allocation_id: "a0".to_owned(),
        reason: "the translog failed".to_owned(),
    });
    assert!(plane.record_lost());
    assert!(plane.ledger().held().next().is_none(), "no longer held");
    plane.apply(&started);
    let sent = reporter.take();
    assert_eq!((sent.len(), sent[0].1), (1, FAILURE));
    let entry = failed(&sent[0].2);
    assert_eq!(entry.allocation_id, "a0");
    assert_eq!(entry.message, "shard failure, reason [the translog failed]");
    assert!(entry.mark_as_stale);
    let why = entry.failure.unwrap().exception;
    assert!(
        why.message
            .unwrap_or_default()
            .contains("the translog failed")
    );
    // Sent once a state, again with the next while the table keeps it,
    // and never once it drops it.
    plane.apply(&started);
    assert!(reporter.take().is_empty());
    let mut next = started.clone();
    next.version = 22;
    plane.apply(&next);
    assert_eq!(reporter.take().len(), 1);
    plane.apply(&test_state(23, "rust-1", &[]));
    assert!(reporter.take().is_empty());
    assert!(
        calls(&engine).iter().all(|c| !c.starts_with("close")),
        "nothing to close"
    );
}

#[test]
fn the_thread_reports_a_copy_lost_while_open_with_no_new_state() {
    let engine = Arc::new(Scripted::default());
    let reporter = Arc::new(Recorder::default());
    let committed = Arc::new(Committed::default());
    let ledger = Arc::new(Mutex::new(Ledger::default()));
    let plane = DataPlane::start(
        "rust-1".to_owned(),
        Arc::clone(&committed),
        (Arc::clone(&ledger), Arc::default()),
        (
            Arc::clone(&engine) as Arc<dyn Engine>,
            Arc::clone(&reporter) as Arc<dyn Reporter>,
        ),
    )
    .unwrap();
    let state = Arc::new(test_state(
        20,
        "rust-1",
        &[(0, true, state::INITIALIZING, "a0")],
    ));
    committed.following(state.nodes.cluster_manager.clone());
    committed.applied(Arc::clone(&state));
    assert!(eventually(|| !reporter.sent.lock().unwrap().is_empty()));
    assert_eq!(reporter.take()[0].1, STARTED);
    let started = Arc::new(test_state(21, "rust-1", &[(0, true, state::STARTED, "a0")]));
    let shard = ledger.lock().unwrap().held().next().unwrap().shard.clone();
    committed.applied(started);
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(reporter.take().is_empty());
    // Lost while open, with no state since: the next wake reports it.
    engine.lost.lock().unwrap().push(Lost {
        shard,
        allocation_id: "a0".to_owned(),
        reason: "the translog failed".to_owned(),
    });
    assert!(eventually(|| !reporter.sent.lock().unwrap().is_empty()));
    let sent = reporter.take();
    assert_eq!(sent[0].1, FAILURE);
    assert_eq!(
        failed(&sent[0].2).message,
        "shard failure, reason [the translog failed]"
    );
    drop(plane);
}
