//! Tests of the serverless writers behind a member's copies, two members
//! over one emulated bucket.

// ARITH: metadata versions stepped from recorded values, never near the bounds.
#![allow(clippy::arithmetic_side_effects, reason = "test versions")]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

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
use super::{Writers, lock};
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
pub(super) struct Member {
    pub(super) writers: Writers,
    holding: Arc<AtomicBool>,
    _bucket: Bucket,
}

pub(super) fn member(store: &Arc<Emulator>, id: &str) -> Member {
    member_as(store, id, &format!("{id}-ephemeral"))
}

/// As [`member`], its process named `ephemeral`.
pub(super) fn member_as(store: &Arc<Emulator>, id: &str, ephemeral: &str) -> Member {
    let bucket = Bucket::over(
        config(id),
        Arc::clone(store) as Arc<dyn BlobStore>,
        (ephemeral, "127.0.0.1:9300"),
    )
    .unwrap();
    let holding = Arc::new(AtomicBool::new(true));
    let mut writers = Writers::over(&bucket, Arc::clone(&holding)).unwrap();
    writers.hold_tries = 2;
    Member {
        writers,
        holding,
        _bucket: bucket,
    }
}

/// The recorded state, its `logs` index marked hybrid and the recording's
/// write block lifted, listing the member `local`.
fn hybrid_on(local: &str) -> ClusterState {
    let mut state = test_state(20, local, &[]);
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

/// As [`hybrid_on`], listing `member-1`.
pub(super) fn hybrid() -> ClusterState {
    hybrid_on("member-1")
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

pub(super) fn copy(state: &ClusterState, primary: bool) -> Assigned {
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

pub(super) fn write(writers: &Writers, id: &str) -> BulkOutcome {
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

fn get(writers: &Writers, id: &str) -> Result<bool, String> {
    writers
        .get(&GetRequest {
            index: INDEX.into(),
            shard: 0,
            id: id.into(),
            realtime: true,
            ..GetRequest::default()
        })
        .map(|answer| answer.found)
        .map_err(|e| format!("{e:?}"))
}

pub(super) fn found(writers: &Writers, id: &str) -> bool {
    get(writers, id).unwrap()
}

pub(super) fn held(writers: &Writers, state: &ClusterState) -> bool {
    writers.role.held(&uuid(state), 0)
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
    let writes = |shard| [&one, &two].map(|m| m.writers.writes(&shard));
    assert_eq!(writes(copy(&state, true).shard), [Some(true), Some(false)]);
    // A listed member holds the head: a promotion now is refused, named.
    let refused = two
        .writers
        .promote(&state, &copy(&state, true))
        .unwrap_err();
    assert!(refused.contains("member-1"), "{refused}");
    // A listed holder is waited for, never revoked: it keeps writing.
    let lease = two._bucket.membership.read("member-1").unwrap().unwrap();
    assert!(!lease.revoked);
    assert!(write(&one.writers, "a2").failure.is_none());
    let lists = store.meter().count(S3Op::List);
    one.writers.close(&copy(&state, true).shard);
    assert!(lock(&one.writers.closing).is_empty(), "given back");
    // With the head free, a replica's read and the closed copy's write
    // are refused, and neither takes the head.
    assert!(get(&two.writers, "a").is_err());
    assert!(!held(&two.writers, &state));
    let late = one.writers.bulk(BulkRequest {
        index: INDEX.into(),
        shard: 0,
        ..BulkRequest::default()
    });
    assert!(late.is_err());
    assert!(!held(&one.writers, &state));
    two.writers.promote(&state, &copy(&state, true)).unwrap();
    assert!(
        found(&two.writers, "a"),
        "the acknowledged write survives the move"
    );
    assert!(write(&two.writers, "b").failure.is_none());
    assert_eq!(writes(copy(&state, true).shard), [Some(false), Some(true)]);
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
    assert_eq!(lock(&one.writers.closing).len(), 1, "kept, owed");
    let puts = store.meter().count(S3Op::Put);
    one.writers.tidy_at(Instant::now());
    assert_eq!(
        store.meter().count(S3Op::Put),
        puts,
        "not due yet: no request"
    );
    let later = Instant::now() + Duration::from_secs(2);
    one.writers.tidy_at(later);
    assert!(store.meter().count(S3Op::Put) > puts, "tried again");
    let wait = lock(&one.writers.closing)
        .values()
        .next()
        .map(|owed| owed.wait)
        .unwrap();
    assert_eq!(wait, Duration::from_secs(2), "each wait twice the last");
    store.fail_next(S3Op::Put, 0);
    one.writers
        .tidy_at(Instant::now() + Duration::from_secs(120));
    assert!(lock(&one.writers.closing).is_empty(), "given back");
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

#[test]
fn a_holder_the_state_no_longer_lists_is_revoked_and_its_writes_replayed() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let one = member(&store, "member-1");
    let mut two = member(&store, "member-2");
    two.writers.hold_tries = 20;
    let before = hybrid();
    one.writers.open(&before, &copy(&before, true)).unwrap();
    assert!(write(&one.writers, "a").failure.is_none());
    // member-1 is gone from the cluster without closing its copy: its
    // lease still stands, its write is only in its log.
    let after = hybrid_on("member-2");
    two.writers.promote(&after, &copy(&after, true)).unwrap();
    assert!(
        found(&two.writers, "a"),
        "the acknowledged write is replayed"
    );
    assert!(write(&two.writers, "b").failure.is_none());
    // The old writer, still holding its slot, is fenced: nothing it takes
    // is acknowledged, and nothing reaches the new one.
    let fenced = write(&one.writers, "c");
    assert!(fenced.failure.is_some(), "{fenced:?}");
    assert!(!found(&two.writers, "c"));
}

fn match_all() -> oss_transport::actions::search_shard::Source {
    oss_transport::actions::search_shard::Source {
        query: None,
        from: 0,
        size: 10,
        min_score: None,
        terminate_after: 0,
        timeout_millis: None,
        track_total_hits_up_to: None,
        fetch_source: None,
        aggregations: Vec::new(),
        pipelines: Vec::new(),
    }
}

fn ask<'a>(
    shard: &'a ShardId,
    source: &'a oss_transport::actions::search_shard::Source,
) -> super::super::super::shard_actions::SearchAsk<'a> {
    super::super::super::shard_actions::SearchAsk {
        shard,
        source,
        now_millis: 0,
    }
}

/// The ids a search of `writers` finds, sorted, with its total.
pub(super) fn searched(writers: &Writers, shard: &ShardId) -> (u64, Vec<String>) {
    let source = match_all();
    let answer = writers.search(&ask(shard, &source)).unwrap();
    let top = answer.top();
    let positions: Vec<usize> = (0..top.scores.len()).collect();
    let mut ids: Vec<String> = answer
        .rows(&positions)
        .unwrap()
        .into_iter()
        .map(|row| row.id)
        .collect();
    ids.sort();
    (top.total, ids)
}

#[test]
fn every_copy_sees_each_refresh_not_only_the_first() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let mut state = hybrid();
    let mut index = state.metadata.indices.remove(INDEX).unwrap();
    index.settings.0.insert(
        "index.refresh_interval".into(),
        SettingValue::String("1ms".into()),
    );
    state.metadata.indices.insert(INDEX.to_owned(), index);
    let one = member(&store, "member-1");
    let two = member(&store, "member-2");
    one.writers.open(&state, &copy(&state, true)).unwrap();
    two.writers.open(&state, &copy(&state, false)).unwrap();
    let shard = copy(&state, false).shard;
    // Before the first publish the replica finds no shard: not held here,
    // so the coordinator tries another copy.
    let source = match_all();
    let refused = two.writers.search(&ask(&shard, &source)).err().unwrap();
    assert!(
        super::super::super::shard_actions::refuse::shard_not_available(&refused),
        "{refused:?}"
    );
    assert!(write(&one.writers, "a").failure.is_none());
    // A refresh is the primary's: a replica's member refuses it, taking no
    // head, and another incarnation is not held.
    let refused = two.writers.refresh(&shard).unwrap_err();
    assert!(super::super::super::shard_actions::refuse::shard_not_available(&refused));
    assert!(!held(&two.writers, &state));
    let mut other = shard.clone();
    other.index.uuid = "another-uuid".into();
    assert!(one.writers.refresh(&other).is_err());
    one.writers.refresh(&shard).unwrap();
    assert_eq!(searched(&one.writers, &shard).0, 1);
    assert_eq!(searched(&two.writers, &shard).0, 1);
    assert!(write(&one.writers, "b").failure.is_none());
    one.writers.refresh(&shard).unwrap();
    std::thread::sleep(Duration::from_millis(5));
    assert_eq!(
        searched(&one.writers, &shard),
        (2, vec!["a".into(), "b".into()])
    );
    assert_eq!(
        searched(&two.writers, &shard),
        (2, vec!["a".into(), "b".into()])
    );
    // A result's rows are all it holds, and dropping it lets them go.
    let pool = || {
        two.writers
            .searcher
            .budget
            .in_use(oss_mem::Pool::QueryExecution)
    };
    let before = pool();
    let answer = two.writers.search(&ask(&shard, &source)).unwrap();
    assert!(
        answer.bytes() > 0 && answer.bytes() < 256,
        "only the rows: {}",
        answer.bytes()
    );
    assert_eq!(pool() - before, answer.bytes());
    drop(answer);
    assert_eq!(pool(), before);
}

#[test]
fn a_replica_searches_what_its_primary_published() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let state = hybrid();
    let one = member(&store, "member-1");
    let two = member(&store, "member-2");
    one.writers.open(&state, &copy(&state, true)).unwrap();
    two.writers.open(&state, &copy(&state, false)).unwrap();
    assert!(write(&one.writers, "a").failure.is_none());
    assert!(write(&one.writers, "b").failure.is_none());
    let info = one.writers.role.index_info(INDEX).unwrap();
    one.writers.role.refresh(&info, 0).unwrap();
    let source = match_all();
    let shard = copy(&state, false).shard;
    let ask = super::super::super::shard_actions::SearchAsk {
        shard: &shard,
        source: &source,
        now_millis: 0,
    };
    for searcher in [&one.writers, &two.writers] {
        let answer = searcher.search(&ask).unwrap();
        assert_eq!(answer.top().total, 2);
        assert!(answer.bytes() > 0, "its bytes are reserved");
        let mut ids: Vec<String> = answer
            .rows(&[0, 1])
            .unwrap()
            .into_iter()
            .map(|row| row.id)
            .collect();
        ids.sort();
        assert_eq!(ids, ["a", "b"]);
        assert!(answer.rows(&[2]).is_err(), "no third hit");
    }
    // Another incarnation of the name is not read.
    let mut other = shard.clone();
    other.index.uuid = "another".into();
    let ask = super::super::super::shard_actions::SearchAsk {
        shard: &other,
        source: &source,
        now_millis: 0,
    };
    assert!(two.writers.search(&ask).is_err());
}

/// `state` with `logs`'s refresh interval set to `every`.
fn refreshing(mut state: ClusterState, every: &str) -> ClusterState {
    let mut index = state.metadata.indices.remove(INDEX).unwrap();
    index.settings.0.remove("index.refresh_interval");
    index.settings.0.insert(
        "index.refresh_interval".into(),
        SettingValue::String(every.into()),
    );
    index.version += 1;
    index.settings_version += 1;
    state.metadata.indices.insert(INDEX.to_owned(), index);
    state.metadata.version += 1;
    state
}

#[test]
fn a_copy_reads_its_register_once_an_interval_and_only_where_its_writer_is_not() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let state = refreshing(hybrid(), "200ms");
    let one = member(&store, "member-1");
    let two = member(&store, "member-2");
    one.writers.open(&state, &copy(&state, true)).unwrap();
    two.writers.open(&state, &copy(&state, false)).unwrap();
    let shard = copy(&state, false).shard;
    assert!(write(&one.writers, "a").failure.is_none());
    let info = one.writers.role.index_info(INDEX).unwrap();
    one.writers.role.refresh(&info, 0).unwrap();
    // Both readers warm.
    searched(&one.writers, &shard);
    searched(&two.writers, &shard);
    let gets = || store.meter().count(S3Op::Get);
    let search = |writers: &Writers| {
        let before = gets();
        searched(writers, &shard);
        gets() - before
    };
    assert_eq!(search(&two.writers), 0, "within its interval: no request");
    assert_eq!(
        search(&one.writers),
        0,
        "the writer's own member never reads it"
    );
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(search(&two.writers), 1, "one register read an interval");
    assert_eq!(search(&two.writers), 0);
    assert_eq!(search(&one.writers), 0);
    // At -1 a copy is never refreshed by reading.
    two.writers.catalog.apply(&refreshing(state.clone(), "-1"));
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(search(&two.writers), 0);
    // A copy closed here lets go of the reader's open shard, so a later
    // incarnation of the name never reads it.
    assert_eq!(two.writers.searcher.open_shards(), 1);
    two.writers.close(&shard);
    assert_eq!(two.writers.searcher.open_shards(), 0);
}
