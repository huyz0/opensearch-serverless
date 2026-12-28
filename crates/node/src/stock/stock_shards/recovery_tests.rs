//! A stock replica's peer recovery, driven by `oss-stock-engine`'s
//! recovery source over a primary in memory, its requests sent to the
//! member's target handlers as a Java primary sends them over the wire.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_stock_wire::bulk::{
    Concrete, ReplicaCheckpoints, ReplicaResponse, ReplicationHeader, Target,
};
use oss_stock_wire::common::TimeValue;
use oss_stock_wire::recovery::actions::{HANDOFF_PRIMARY_CONTEXT, PREPARE_TRANSLOG};
use oss_stock_wire::recovery::{PrepareForTranslogRequest, RecoveryHeader};
use oss_stock_wire::replication::actions::{
    GLOBAL_CHECKPOINT_SYNC_REPLICA, RETENTION_LEASE_BACKGROUND_SYNC_REPLICA,
};
use oss_stock_wire::replication::{
    GlobalCheckpointSyncRequest, RetentionLeaseBackgroundSyncRequest, RetentionLeases,
};
use oss_testkit::TempDir;
use oss_transport::client::CallError;
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::server::Handlers;
use oss_transport::stream::{Input, TaskId};

use super::super::data_plane::{Engine, INDEX, Prepared};
use super::add_handlers;
use super::recovery::{After, after};
use super::recovery_support::{
    LOCAL, Primary, assigned, call, encode, found, ids, member, opensearch, remote, settle, shard,
    state_with,
};
use super::replica_syncs::PROMOTION_LATER;
use super::target_actions::HANDOFF_LATER;

// AC-1, AC-4
#[test]
fn a_replica_recovers_its_primarys_files_and_operations_then_opens() {
    let root = TempDir::new("stock-recovery-files");
    let primary = Primary::new(6, true);
    let state = state_with(Some("r0"));
    let (stock, _, _) = member(&root, &primary, state.clone());
    let copy = assigned("r0");
    assert!(matches!(stock.prepare(&state, &copy), Prepared::Pending));
    assert!(matches!(settle(&stock, &state, &copy), Prepared::Ready));
    stock.open(&state, &copy).unwrap();
    for id in ids("a", 6) {
        assert!(found(&stock, &id), "{id} recovered");
    }
    let starts = primary.starts.lock().unwrap();
    assert_eq!(starts.len(), 1);
    let (start, seq_no_based) = &starts[0];
    assert_eq!(start.target_allocation_id, "r0");
    assert_eq!(start.target_node.id, LOCAL);
    assert_eq!(start.starting_seq_no, -2, "a new copy asks for files");
    assert!(start.metadata.files.is_empty());
    assert!(!seq_no_based);
}

// AC-2
#[test]
fn a_copy_that_holds_files_recovers_by_sequence_number() {
    let root = TempDir::new("stock-recovery-ops");
    let primary = Primary::new(6, false);
    let state = state_with(Some("r0"));
    let (stock, _, _) = member(&root, &primary, state.clone());
    let copy = assigned("r0");
    assert!(matches!(settle(&stock, &state, &copy), Prepared::Ready));
    stock.open(&state, &copy).unwrap();
    stock.close(&copy.shard);
    // Kept in the primary's translog: no flush trims the history the copy
    // asks for.
    primary.write_flushing("b", 3, false);
    // Assigned again under a new allocation id, over the same directory.
    let again = state_with(Some("r1"));
    let (stock, _, _) = member(&root, &primary, again.clone());
    let copy = assigned("r1");
    assert!(matches!(settle(&stock, &again, &copy), Prepared::Ready));
    stock.open(&again, &copy).unwrap();
    for id in ids("a", 6).into_iter().chain(ids("b", 3)) {
        assert!(found(&stock, &id), "{id} recovered");
    }
    let starts = primary.starts.lock().unwrap();
    let (start, seq_no_based) = starts.last().unwrap();
    assert!(start.starting_seq_no >= 0, "{}", start.starting_seq_no);
    assert!(!start.metadata.files.is_empty());
    assert!(seq_no_based, "only operations sent");
}

// AC-3
#[test]
fn a_primary_not_ready_is_asked_again_and_another_failure_fails_the_copy() {
    let root = TempDir::new("stock-recovery-retry");
    let primary = Primary::new(2, false);
    primary.failures.lock().unwrap().extend([
        CallError::Remote(opensearch(92)),
        CallError::Remote(opensearch(11)),
    ]);
    let state = state_with(Some("r0"));
    let (stock, _, _) = member(&root, &primary, state.clone());
    let copy = assigned("r0");
    assert!(matches!(settle(&stock, &state, &copy), Prepared::Ready));
    stock.open(&state, &copy).unwrap();
    {
        let starts = primary.starts.lock().unwrap();
        assert_eq!(starts.len(), 3, "two refused, then recovered");
        let mut ids: Vec<i64> = starts.iter().map(|(s, _)| s.recovery_id).collect();
        ids.dedup();
        assert_eq!(ids.len(), 3, "each attempt is a new recovery");
    }
    // Any other failure fails the copy, which is no longer held.
    let root = TempDir::new("stock-recovery-fail");
    let primary = Primary::new(2, false);
    primary
        .failures
        .lock()
        .unwrap()
        .push_back(CallError::Remote(remote(14, "disk full on the primary")));
    let (stock, _, _) = member(&root, &primary, state.clone());
    match settle(&stock, &state, &copy) {
        Prepared::Failed(why) => assert!(why.contains("disk full on the primary"), "{why}"),
        _ => panic!("failed"),
    }
    assert!(stock.slot(&copy.shard).is_none());
    assert!(stock.open(&state, &copy).is_err());
}

// AC-3
#[test]
fn a_copy_no_longer_assigned_stops_its_recovery() {
    let root = TempDir::new("stock-recovery-gone");
    let primary = Primary::new(2, false);
    primary
        .failures
        .lock()
        .unwrap()
        .push_back(CallError::Remote(opensearch(92)));
    let state = state_with(Some("r0"));
    let (stock, committed, _) = member(&root, &primary, state.clone());
    let copy = assigned("r0");
    assert!(matches!(stock.prepare(&state, &copy), Prepared::Pending));
    // The next state assigns the copy elsewhere.
    let moved = state_with(None);
    committed.applied(Arc::new(moved));
    let by = Instant::now() + Duration::from_secs(10);
    while stock.slot(&copy.shard).is_some() && Instant::now() < by {
        stock.tidy();
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(stock.slot(&copy.shard).is_none(), "let go");
    assert_eq!(primary.starts.lock().unwrap().len(), 1, "not asked again");
}

// AC-3
#[test]
fn start_failures_are_told_apart_as_java_does() {
    let wrapped = |inner: RemoteException| {
        let mut e = opensearch(76);
        e.cause = Some(Box::new(inner));
        CallError::Remote(e)
    };
    let state_sync = After::Retry(Duration::from_millis(500));
    let network = After::Retry(Duration::from_secs(5));
    for (error, expected) in [
        (CallError::Remote(opensearch(92)), state_sync.clone()),
        (CallError::Remote(opensearch(11)), state_sync.clone()),
        (CallError::Remote(opensearch(16)), state_sync.clone()),
        (CallError::Remote(opensearch(41)), state_sync.clone()),
        (CallError::Remote(opensearch(99)), state_sync.clone()),
        (wrapped(opensearch(92)), state_sync.clone()),
        (CallError::Remote(opensearch(84)), network.clone()),
        (CallError::Remote(opensearch(133)), network.clone()),
        (CallError::Refused, network.clone()),
        (CallError::Timeout, network.clone()),
    ] {
        assert_eq!(after(&error), expected, "{error:?}");
    }
    for error in [
        CallError::Remote(opensearch(2)),
        CallError::Remote(remote(14, "x")),
        wrapped(remote(14, "x")),
        CallError::TooLarge,
    ] {
        assert!(matches!(after(&error), After::Fail(_)), "{error:?}");
    }
}

fn sync_body(
    action: &str,
    allocation_id: &str,
    primary_term: i64,
    global_checkpoint: i64,
) -> Vec<u8> {
    let header = ReplicationHeader {
        parent: TaskId::EMPTY,
        target: Target::Full {
            shard: Some(shard()),
            index: INDEX.into(),
        },
        wait_for_active_shards: -2,
        timeout: TimeValue::millis(60_000),
        routed_version: 0,
    };
    let replica = Some(ReplicaCheckpoints {
        global_checkpoint,
        max_seq_no_of_updates_or_deletes: -2,
    });
    if action == GLOBAL_CHECKPOINT_SYNC_REPLICA {
        let concrete = Concrete {
            target_allocation_id: allocation_id.into(),
            primary_term,
            replica,
            request: GlobalCheckpointSyncRequest { header },
        };
        encode(|o| concrete.write(o, |r, o| r.write(o)))
    } else {
        let concrete = Concrete {
            target_allocation_id: allocation_id.into(),
            primary_term,
            replica,
            request: RetentionLeaseBackgroundSyncRequest {
                header,
                leases: RetentionLeases {
                    primary_term: 1,
                    version: 1,
                    leases: Vec::new(),
                },
            },
        };
        encode(|o| concrete.write(o, |r, o| r.write(o)))
    }
}

fn kind(e: &RemoteException) -> Option<ExceptionKind> {
    e.root().kind.clone()
}

// AC-4, AC-5
#[test]
fn the_syncs_and_stray_requests_reach_only_the_copy_held() {
    let root = TempDir::new("stock-recovery-syncs");
    let primary = Primary::new(4, false);
    let state = state_with(Some("r0"));
    let (stock, _, handlers) = member(&root, &primary, state.clone());
    let copy = assigned("r0");
    assert!(matches!(settle(&stock, &state, &copy), Prepared::Ready));
    stock.open(&state, &copy).unwrap();

    for action in [
        GLOBAL_CHECKPOINT_SYNC_REPLICA,
        RETENTION_LEASE_BACKGROUND_SYNC_REPLICA,
    ] {
        let answer = call(&handlers, action, &sync_body(action, "r0", 1, 3)).unwrap();
        let answer = ReplicaResponse::read(&mut Input::new(&answer)).unwrap();
        assert_eq!(answer.local_checkpoint, 3, "{action}");
        assert_eq!(answer.global_checkpoint, 3, "{action}");
    }
    let other = call(
        &handlers,
        GLOBAL_CHECKPOINT_SYNC_REPLICA,
        &sync_body(GLOBAL_CHECKPOINT_SYNC_REPLICA, "x9", 1, 3),
    )
    .unwrap_err();
    assert_eq!(kind(&other), Some(ExceptionKind::OpenSearch(11)));
    let old = call(
        &handlers,
        GLOBAL_CHECKPOINT_SYNC_REPLICA,
        &sync_body(GLOBAL_CHECKPOINT_SYNC_REPLICA, "r0", 0, 3),
    )
    .unwrap_err();
    assert!(old.root().message.as_deref().unwrap().contains("too old"));
    let newer = call(
        &handlers,
        GLOBAL_CHECKPOINT_SYNC_REPLICA,
        &sync_body(GLOBAL_CHECKPOINT_SYNC_REPLICA, "r0", 2, 3),
    )
    .unwrap_err();
    assert!(
        newer
            .root()
            .message
            .as_deref()
            .unwrap()
            .contains(PROMOTION_LATER)
    );

    // A target request naming no recovery under way is a shard not held.
    let stray = PrepareForTranslogRequest {
        header: RecoveryHeader {
            parent: TaskId::EMPTY,
            request_seq_no: 1,
        },
        recovery_id: 999,
        shard: shard(),
        total_translog_ops: 0,
    };
    let refused = call(&handlers, PREPARE_TRANSLOG, &encode(|o| stray.write(o))).unwrap_err();
    assert_eq!(kind(&refused), Some(ExceptionKind::OpenSearch(11)));
    let handoff = call(&handlers, HANDOFF_PRIMARY_CONTEXT, &[]).unwrap_err();
    assert_eq!(handoff.message.as_deref(), Some(HANDOFF_LATER));
}

// AC-6
#[test]
fn a_member_holding_no_stock_shards_adds_no_replica_actions() {
    let mut handlers = Handlers::new();
    add_handlers(&mut handlers, None);
    assert!(handlers.is_empty());
}
