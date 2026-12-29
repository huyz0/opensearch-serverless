//! A stock replica's peer recovery, driven by `oss-stock-engine`'s
//! recovery source over a primary in memory, its requests sent to the
//! member's target handlers as a Java primary sends them over the wire.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_stock_wire::bulk::ReplicaResponse;
use oss_stock_wire::recovery::actions::{HANDOFF_PRIMARY_CONTEXT, PREPARE_TRANSLOG};
use oss_stock_wire::recovery::{PrepareForTranslogRequest, RecoveryHeader};
use oss_stock_wire::replication::actions::{
    GLOBAL_CHECKPOINT_SYNC_REPLICA, RETENTION_LEASE_BACKGROUND_SYNC_REPLICA,
};
use oss_testkit::TempDir;
use oss_transport::actions::read::GetRequest;
use oss_transport::client::CallError;
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::server::Handlers;
use oss_transport::stream::{Input, TaskId};

use super::super::data_plane::{Engine, INDEX, NoBucket, Prepared, without_logs};
use super::recovery::{After, Job, after};
use super::recovery_support::{
    LOCAL, Primary, assigned, call, encode, member, opensearch, remote, settle, shard, state_with,
};
use super::replica_support::sync_body;
use super::target_actions::HANDOFF_LATER;
use super::{Split, StockShards, add_handlers};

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
    // A checkpoint sync while it recovered reached its open engine, which
    // answered its own checkpoint: the commit's, before any operation.
    let synced = primary.answered_while_recovering.lock().unwrap()[0];
    assert_eq!(synced.local_checkpoint, 2);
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
    // The data plane's wake reaches the stock engine through the split.
    let split = Split {
        marked: Arc::new(NoBucket),
        stock: Arc::clone(&stock),
    };
    let by = Instant::now() + Duration::from_secs(10);
    while stock.slot(&copy.shard).is_some() && Instant::now() < by {
        split.tidy();
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(stock.slot(&copy.shard).is_none(), "let go");
    // Asked at most once, before the copy moved, and never again.
    assert!(primary.starts.lock().unwrap().len() <= 1);
}

// AC-3
#[test]
fn a_recovered_copy_unassigned_before_it_opens_is_let_go_and_a_deleted_one_removed() {
    let root = TempDir::new("stock-recovery-deleted");
    let primary = Primary::new(2, false);
    let state = state_with(Some("r0"));
    let (stock, committed, _) = member(&root, &primary, state.clone());
    let copy = assigned("r0");
    assert!(matches!(settle(&stock, &state, &copy), Prepared::Ready));
    let dir = root
        .path()
        .join("stock")
        .join(&copy.shard.index.uuid)
        .join("0");
    assert!(dir.join("index").exists());
    // The index is deleted before the data plane opens the copy.
    committed.applied(Arc::new(without_logs(state, 2, true)));
    let split = Split {
        marked: Arc::new(NoBucket),
        stock: Arc::clone(&stock),
    };
    split.tidy();
    assert!(stock.slot(&copy.shard).is_none(), "let go");
    assert!(!dir.exists(), "its files removed");
}

// AC-3
#[test]
fn a_recovery_the_source_cancels_starts_again_without_a_failure() {
    let root = TempDir::new("stock-recovery-cancel");
    let primary = Primary::new(2, false);
    primary
        .failures
        .lock()
        .unwrap()
        .push_back(CallError::Remote(opensearch(2)));
    let state = state_with(Some("r0"));
    let (stock, _, _) = member(&root, &primary, state.clone());
    let copy = assigned("r0");
    assert!(matches!(settle(&stock, &state, &copy), Prepared::Ready));
    stock.open(&state, &copy).unwrap();
    assert_eq!(
        primary.starts.lock().unwrap().len(),
        2,
        "cancelled, then again"
    );
}

// AC-4
#[test]
fn a_request_sent_again_gets_its_first_answer_a_failure_included() {
    let mut job = Job::new(7);
    assert_eq!(job.answered(0), None);
    job.answer(1, Ok(None));
    assert_eq!(job.answered(1), Some(Ok(None)), "kept above the checkpoint");
    job.answer(0, Ok(Some(4)));
    assert_eq!(job.answered_to, 1, "the checkpoint moves past both");
    assert!(job.answers.is_empty());
    assert_eq!(job.answered(0), Some(Ok(None)));
    let failed = remote(14, "a chunk past the file's length");
    job.answer(2, Err(failed.clone()));
    job.answer(3, Ok(None));
    assert_eq!(
        job.answered(2),
        Some(Err(failed)),
        "a failure is answered again"
    );
    assert_eq!(job.answered_to, 1, "and holds the checkpoint");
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
        (CallError::Refused, network.clone()),
        (CallError::Busy, network.clone()),
    ] {
        assert_eq!(after(&error), expected, "{error:?}");
    }
    // A source's cancel lets the copy go unreported.
    assert!(matches!(
        after(&CallError::Remote(opensearch(2))),
        After::Drop(_)
    ));
    assert!(matches!(after(&wrapped(opensearch(2))), After::Drop(_)));
    for error in [
        CallError::Remote(opensearch(133)),
        CallError::Timeout,
        CallError::Remote(remote(14, "x")),
        wrapped(remote(14, "x")),
        CallError::TooLarge,
    ] {
        assert!(matches!(after(&error), After::Fail(_)), "{error:?}");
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
    // A newer term is a primary promoted elsewhere: the copy follows it,
    // and its old primary's term is then too old.
    call(
        &handlers,
        GLOBAL_CHECKPOINT_SYNC_REPLICA,
        &sync_body(GLOBAL_CHECKPOINT_SYNC_REPLICA, "r0", 2, 3),
    )
    .unwrap();
    let stale = call(
        &handlers,
        GLOBAL_CHECKPOINT_SYNC_REPLICA,
        &sync_body(GLOBAL_CHECKPOINT_SYNC_REPLICA, "r0", 1, 3),
    )
    .unwrap_err();
    assert!(stale.root().message.as_deref().unwrap().contains("too old"));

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

fn found(stock: &StockShards, id: &str) -> bool {
    stock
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

fn ids(prefix: &str, n: usize) -> Vec<String> {
    (0..n).map(|i| format!("{prefix}{i}")).collect()
}
