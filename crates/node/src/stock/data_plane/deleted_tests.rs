//! A copy of an index the state deleted is dropped, not closed; an index
//! merely absent is closed as before.

use std::sync::{Arc, Mutex};

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::customs::common::Index;
use oss_stock_cluster_state::customs::graveyard::{Graveyard, Tombstone};
use oss_stock_cluster_state::customs::value::Value;
use oss_stock_cluster_state::routing::shard::state;

use super::super::Plane;
use super::super::engine::Engine;
use super::super::plan::Ledger;
use super::super::report::Reporter;
use super::super::support::{INDEX, Recorder, Scripted, test_state};
use super::deleted;

fn uuid(state: &ClusterState) -> String {
    let index = state.metadata.indices.get(INDEX).unwrap();
    index.settings.get("index.uuid").unwrap().to_owned()
}

/// `state` with `logs` gone from its metadata and routing table, and with
/// a tombstone for it when `tombstone`.
fn without_logs(mut state: ClusterState, version: i64, tombstone: bool) -> ClusterState {
    let uuid = uuid(&state);
    state.version = version;
    state.metadata.indices.remove(INDEX);
    state.routing_table.indices.remove(INDEX);
    if tombstone {
        let graveyard = Graveyard {
            tombstones: vec![Tombstone {
                index: Index {
                    name: INDEX.to_owned(),
                    uuid,
                },
                delete_date_millis: 1,
            }],
        };
        state
            .metadata
            .customs
            .insert(Graveyard::NAME.to_owned(), Box::new(graveyard));
    } else {
        state.metadata.customs.remove(Graveyard::NAME);
    }
    state
}

fn plane() -> (Plane, Arc<Scripted>) {
    let engine = Arc::new(Scripted::default());
    let plane = Plane {
        local: "rust-1".to_owned(),
        ledger: Arc::new(Mutex::new(Ledger::default())),
        settled: Arc::default(),
        engine: Arc::clone(&engine) as Arc<dyn Engine>,
        reporter: Arc::new(Recorder::default()) as Arc<dyn Reporter>,
        stopping: Arc::default(),
        stop_by: Arc::default(),
    };
    (plane, engine)
}

#[test]
fn an_index_is_deleted_only_when_gone_and_tombstoned() {
    let live = test_state(20, "rust-1", &[]);
    let id = uuid(&live);
    assert!(!deleted(&live, &id), "a live index");
    assert!(
        !deleted(&without_logs(live.clone(), 21, false), &id),
        "absent alone"
    );
    assert!(deleted(&without_logs(live.clone(), 21, true), &id));
    assert!(
        !deleted(&without_logs(live, 21, true), "another"),
        "another uuid"
    );
}

#[test]
fn a_held_copy_of_a_deleted_index_is_dropped_and_of_an_absent_one_closed() {
    for (tombstone, call) in [(true, "drop 0"), (false, "close 0")] {
        let (plane, engine) = plane();
        let state = test_state(20, "rust-1", &[(0, true, state::INITIALIZING, "a0")]);
        assert!(plane.apply(&state));
        engine.calls.lock().unwrap().clear();
        assert!(plane.apply(&without_logs(state, 21, tombstone)));
        assert_eq!(*engine.calls.lock().unwrap(), vec![call.to_owned()]);
    }
}
