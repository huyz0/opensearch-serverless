//! Tests of the serverless writers behind a member's copies, two members
//! over one emulated bucket.

// ARITH: metadata versions stepped from recorded values, never near the bounds.
#![allow(clippy::arithmetic_side_effects, reason = "test versions")]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::wire::settings::SettingValue;
use oss_stock_wire::shard::{Index, ShardId};
use oss_transport::actions::read::GetRequest;
use oss_transport::actions::write::{BulkOperation, BulkOutcome, BulkRequest, UNASSIGNED_SEQ_NO};

use super::super::super::catalog::marker::Storage;
use super::super::super::catalog::view::UUID_KEY;
use super::super::super::shard_actions::Copy;
use super::super::Bucket;
use super::super::engine::Engine;
use super::super::plan::Assigned;
use super::super::support::{INDEX, test_state};
use super::Writers;
use crate::boot::NodeConfig;

fn config(id: &str) -> Arc<NodeConfig> {
    Arc::new(
        NodeConfig::from_lookup(|key| match key {
            "OSS_STORE" => Some("fs".into()),
            "OSS_FS_ROOT" => Some(".".into()),
            "OSS_NODE_ID" => Some(id.into()),
            "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".into()),
            _ => None,
        })
        .unwrap(),
    )
}

/// A member's writers over `store`, held by the fence.
struct Member {
    writers: Writers,
    holding: Arc<AtomicBool>,
    _bucket: Bucket,
}

fn member(store: &Arc<Emulator>, id: &str) -> Member {
    let bucket = Bucket::over(
        config(id),
        Arc::clone(store) as Arc<dyn BlobStore>,
        (&format!("{id}-ephemeral"), "127.0.0.1:9300"),
    )
    .unwrap();
    let holding = Arc::new(AtomicBool::new(true));
    let writers = Writers::over(&bucket, Arc::clone(&holding)).unwrap();
    Member {
        writers,
        holding,
        _bucket: bucket,
    }
}

/// The recorded state, its `logs` index marked hybrid and the recording's
/// write block lifted.
fn hybrid() -> ClusterState {
    let mut state = test_state(20, "rust-1", &[]);
    let mut index = state.metadata.indices.remove(INDEX).unwrap();
    index.settings.0.remove("index.blocks.write");
    index.settings.0.insert(
        Storage::Hybrid.marker().to_owned(),
        SettingValue::String("true".into()),
    );
    index.version += 1;
    index.settings_version += 1;
    state.metadata.indices.insert(INDEX.to_owned(), index);
    state.metadata.version += 1;
    state
}

fn uuid(state: &ClusterState) -> String {
    state
        .metadata
        .indices
        .get(INDEX)
        .unwrap()
        .settings
        .get(UUID_KEY)
        .unwrap()
        .to_owned()
}

fn copy(state: &ClusterState, primary: bool) -> Assigned {
    Assigned {
        shard: ShardId {
            index: Index {
                name: INDEX.into(),
                uuid: uuid(state),
            },
            id: 0,
        },
        copy: Copy {
            allocation_id: "a0".into(),
            primary,
            primary_term: 1,
        },
        initializing: true,
        relocation_target: false,
        recovery: "existing",
    }
}

fn write(writers: &Writers, id: &str) -> BulkOutcome {
    let mut answer = writers
        .bulk(BulkRequest {
            index: INDEX.into(),
            shard: 0,
            operations: vec![BulkOperation {
                id: id.into(),
                source: "{}".into(),
                if_seq_no: UNASSIGNED_SEQ_NO,
                ..BulkOperation::default()
            }],
            ..BulkRequest::default()
        })
        .unwrap();
    answer.outcomes.remove(0)
}

fn found(writers: &Writers, id: &str) -> bool {
    writers
        .get(&GetRequest {
            index: INDEX.into(),
            shard: 0,
            id: id.into(),
            realtime: true,
            ..GetRequest::default()
        })
        .unwrap()
        .found
}

#[test]
fn a_primary_opens_writes_and_closes_and_the_promoted_copy_reads_every_write() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let state = hybrid();
    let one = member(&store, "member-1");
    let two = member(&store, "member-2");
    one.writers.open(&state, &copy(&state, true)).unwrap();
    two.writers.open(&state, &copy(&state, false)).unwrap();
    assert!(write(&one.writers, "a").failure.is_none());
    assert!(found(&one.writers, "a"));
    // The other member holds the head: a promotion now is refused, named.
    let refused = two
        .writers
        .promote(&state, &copy(&state, true))
        .unwrap_err();
    assert!(refused.contains("member-1"), "{refused}");
    let lists = store.meter().count(S3Op::List);
    one.writers.close(&copy(&state, true).shard);
    assert!(one.writers.closing().is_empty(), "given back");
    two.writers.promote(&state, &copy(&state, true)).unwrap();
    assert!(
        found(&two.writers, "a"),
        "the acknowledged write survives the move"
    );
    assert!(write(&two.writers, "b").failure.is_none());
    assert_eq!(store.meter().count(S3Op::List), lists, "no LIST");
}

#[test]
fn a_member_the_fence_does_not_hold_refuses_writes() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let state = hybrid();
    let one = member(&store, "member-1");
    one.writers.open(&state, &copy(&state, true)).unwrap();
    one.holding.store(false, Ordering::Release);
    let refused = write(&one.writers, "a");
    assert!(refused.failure.is_some(), "{refused:?}");
    one.holding.store(true, Ordering::Release);
    assert!(write(&one.writers, "a").failure.is_none());
}

#[test]
fn a_close_that_keeps_its_shard_is_retried_until_given_back() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let state = hybrid();
    let one = member(&store, "member-1");
    one.writers.open(&state, &copy(&state, true)).unwrap();
    assert!(write(&one.writers, "a").failure.is_none());
    store.fail_next(S3Op::Put, 1_000);
    one.writers.close(&copy(&state, true).shard);
    assert_eq!(one.writers.closing().len(), 1, "kept, owed");
    one.writers.tidy();
    assert_eq!(one.writers.closing().len(), 1, "still failing");
    store.fail_next(S3Op::Put, 0);
    one.writers.tidy();
    assert!(one.writers.closing().is_empty(), "given back");
    let two = member(&store, "member-2");
    two.writers.promote(&state, &copy(&state, true)).unwrap();
    assert!(found(&two.writers, "a"));
}

#[test]
fn a_copy_of_an_index_the_state_does_not_mark_fails_by_name() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let plain = test_state(20, "rust-1", &[]);
    let one = member(&store, "member-1");
    let refused = one.writers.open(&plain, &copy(&plain, true)).unwrap_err();
    assert!(refused.contains("not a hybrid or ebs index"), "{refused}");
}
