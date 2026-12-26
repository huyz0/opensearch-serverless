//! What holds a member's packs beyond the commit registers: the stock
//! snapshots in progress.

use oss_stock_cluster_state::customs::common::{Snapshot, SnapshotId};
use oss_stock_cluster_state::customs::snapshots::{IndexId, SnapshotEntry, Snapshots};
use oss_stock_cluster_state::customs::value::Value;
use oss_stock_cluster_state::map::Map;
use oss_stock_cluster_state::wire::generic::GenericValue;

use super::super::support::{INDEX, test_state};
use super::snapshotting;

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
