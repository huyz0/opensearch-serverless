//! What holds a member's packs beyond the commit registers: the stock
//! snapshots in progress.

use oss_stock_cluster_state::customs::common::{Snapshot, SnapshotId};
use oss_stock_cluster_state::customs::snapshots::{IndexId, SnapshotEntry, Snapshots};
use oss_stock_cluster_state::customs::value::Value;
use oss_stock_cluster_state::map::Map;
use oss_stock_cluster_state::wire::generic::GenericValue;

use super::super::support::{INDEX, test_state};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use oss_stock_cluster_state::customs::pipelines::StoredScripts;

use super::super::closed::Applied;
use super::{snapshotting, stock_pass};

/// A snapshot started over `index`.
fn entry(index: &str) -> SnapshotEntry {
    SnapshotEntry {
        snapshot: Snapshot {
            repository: "repo".to_owned(),
            id: SnapshotId {
                name: "snap".to_owned(),
                uuid: "s-uuid".to_owned(),
            },
        },
        include_global_state: false,
        partial: false,
        state: 1,
        indices: vec![IndexId {
            name: index.to_owned(),
            id: "repo-index-id".to_owned(),
            shard_path_type: 0,
        }],
        start_time: 1,
        shards: Map::default(),
        repository_state_id: 1,
        failure: None,
        user_metadata: GenericValue::Null,
        version: 0,
        data_streams: Vec::new(),
        source: None,
        clones: Map::default(),
        remote_store_shallow_copy: false,
        remote_store_shallow_copy_v2: false,
    }
}

#[test]
fn a_snapshot_in_progress_holds_its_indices_and_no_other() {
    let mut state = test_state(20, "rust-1", &[]);
    assert!(!snapshotting(&state, INDEX), "no snapshot");
    let snapshots = Snapshots {
        entries: vec![entry(INDEX)],
    };
    state
        .customs
        .insert(Snapshots::NAME.to_owned(), Box::new(snapshots));
    assert!(snapshotting(&state, INDEX));
    assert!(!snapshotting(&state, "other"));
}

#[test]
fn a_snapshots_entry_that_does_not_read_holds_every_index() {
    let mut state = test_state(20, "rust-1", &[]);
    state.customs.insert(
        Snapshots::NAME.to_owned(),
        Box::new(StoredScripts::default()),
    );
    assert!(snapshotting(&state, INDEX));
    assert!(snapshotting(&state, "other"));
}

#[test]
fn a_pass_opens_only_while_the_fence_holds_and_a_state_is_applied() {
    let holding = Arc::new(AtomicBool::new(false));
    let state = Arc::new(test_state(20, "rust-1", &[]));
    let applied_now = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&applied_now);
    let applied: Applied =
        Arc::new(move || seen.load(Ordering::Acquire).then(|| Arc::clone(&state)));
    let pass = stock_pass(Arc::clone(&holding), applied);
    assert!(!(pass.gate)(), "neither");
    assert!(
        pass.holds.holds(INDEX, "u").is_err(),
        "no state: unreadable"
    );
    holding.store(true, Ordering::Release);
    assert!(!(pass.gate)(), "no applied state");
    applied_now.store(true, Ordering::Release);
    assert!((pass.gate)(), "both");
    assert!(!pass.holds.holds(INDEX, "u").unwrap(), "no snapshot");
    holding.store(false, Ordering::Release);
    assert!(!(pass.gate)(), "the fence let go");
}
