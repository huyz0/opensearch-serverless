//! A stock replica held here taking its primary's writes, refreshes and
//! flushes, as a Java primary sends them over the wire.

use std::sync::Arc;

use lucene_store::FsDirectory;
use oss_doc::mapping::Mapping;
use oss_stock_engine::engine::LocalShard;
use oss_stock_engine::translog::{FsDisk, TranslogDisk};
use oss_stock_wire::bulk::actions::BULK_SHARD_REPLICA;
use oss_stock_wire::bulk::{RefreshPolicy, ReplicaResponse};
use oss_stock_wire::replication::actions::RESYNC_REPLICA;
use oss_testkit::TempDir;
use oss_transport::actions::read::GetRequest;
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::stream::Input;

use super::super::data_plane::{Engine, INDEX, Prepared};
use super::StockShards;
use super::recovery_support::{Primary, assigned, call, member, settle, state_with};
use super::replica_permit::PROMOTION_LATER;
use super::replica_support::{Item, To, bulk_body, flush_body, refresh_body, resync_body};
use super::replica_writes::{FLUSH_REPLICA, REFRESH_REPLICA};

const TO: To<'static> = To {
    allocation_id: "r0",
    primary_term: 1,
    global_checkpoint: 3,
};

fn read(answer: &[u8]) -> ReplicaResponse {
    ReplicaResponse::read(&mut Input::new(answer)).unwrap()
}

/// The document `id`'s sequence number and version, if the copy has it.
fn doc(stock: &StockShards, id: &str) -> Option<(i64, i64)> {
    let got = stock
        .get(&GetRequest {
            index: INDEX.into(),
            shard: 0,
            id: id.into(),
            realtime: true,
            ..GetRequest::default()
        })
        .unwrap();
    got.found.then_some((got.seq_no, got.version))
}

fn message(e: &RemoteException) -> &str {
    e.root().message.as_deref().unwrap_or("")
}

// AC-1, AC-2
#[test]
fn a_replica_takes_its_primarys_writes_at_their_numbers() {
    let root = TempDir::new("stock-replica-writes");
    let primary = Primary::new(4, false);
    let state = state_with(Some("r0"));
    let (stock, _, handlers) = member(&root, &primary, state.clone());
    let copy = assigned("r0");
    assert!(matches!(settle(&stock, &state, &copy), Prepared::Ready));
    stock.open(&state, &copy).unwrap();

    let body = bulk_body(
        TO,
        RefreshPolicy::Immediate,
        &[
            Item::Index("c0", 4, 1),
            Item::Failed("c1", 5),
            Item::Unnumbered("c2"),
            Item::Noop("a0"),
            Item::Delete("a1", 6, 2),
        ],
    );
    let first = read(&call(&handlers, BULK_SHARD_REPLICA, &body).unwrap());
    // 4, the no-op at 5 and 6 leave no gap; the primary's checkpoint is
    // taken.
    assert_eq!((first.local_checkpoint, first.global_checkpoint), (6, 3));
    assert_eq!(doc(&stock, "c0"), Some((4, 1)), "at the primary's number");
    assert_eq!(doc(&stock, "a1"), None, "deleted");
    assert_eq!(doc(&stock, "c1"), None, "a failure is a no-op");
    assert_eq!(doc(&stock, "c2"), None);
    assert_eq!(doc(&stock, "a0"), Some((0, 1)), "an update's no-op skipped");

    // Sent again, as a primary does after a lost answer: nothing changes.
    let again = read(&call(&handlers, BULK_SHARD_REPLICA, &body).unwrap());
    assert_eq!(again, first);
    assert_eq!(doc(&stock, "c0"), Some((4, 1)));
}

// AC-3
#[test]
fn a_recovering_copy_takes_writes_and_leaves_refreshes_to_its_recovery() {
    let root = TempDir::new("stock-replica-writes-recovering");
    let primary = Primary::new(4, false);
    primary.while_recovering.lock().unwrap().extend([
        (
            BULK_SHARD_REPLICA,
            bulk_body(TO, RefreshPolicy::WaitUntil, &[Item::Index("late", 4, 1)]),
        ),
        (REFRESH_REPLICA, refresh_body(TO)),
        (FLUSH_REPLICA, flush_body(TO, true)),
    ]);
    let state = state_with(Some("r0"));
    let (stock, _, _) = member(&root, &primary, state.clone());
    let copy = assigned("r0");
    assert!(matches!(settle(&stock, &state, &copy), Prepared::Ready));
    stock.open(&state, &copy).unwrap();
    assert_eq!(primary.answered_while_recovering.lock().unwrap().len(), 4);
    assert_eq!(doc(&stock, "late"), Some((4, 1)));
    assert_eq!(doc(&stock, "a3"), Some((3, 1)), "the recovery's own");
}

// AC-4
#[test]
fn refreshes_and_flushes_reach_an_open_copy() {
    let root = TempDir::new("stock-replica-flush");
    let primary = Primary::new(4, false);
    let state = state_with(Some("r0"));
    let (stock, _, handlers) = member(&root, &primary, state.clone());
    let copy = assigned("r0");
    assert!(matches!(settle(&stock, &state, &copy), Prepared::Ready));
    stock.open(&state, &copy).unwrap();
    call(
        &handlers,
        BULK_SHARD_REPLICA,
        &bulk_body(TO, RefreshPolicy::None, &[Item::Index("c0", 4, 1)]),
    )
    .unwrap();
    // The primary's checkpoint moves past the write.
    let to = To {
        global_checkpoint: 4,
        ..TO
    };
    let refreshed = read(&call(&handlers, REFRESH_REPLICA, &refresh_body(to)).unwrap());
    assert_eq!(refreshed.local_checkpoint, 4);
    let flushed = read(&call(&handlers, FLUSH_REPLICA, &flush_body(to, true)).unwrap());
    assert_eq!((flushed.local_checkpoint, flushed.global_checkpoint), (4, 4));
    // The flush committed every operation: let go, the copy's files open
    // with nothing to replay.
    stock.close(&copy.shard);
    let dir = root
        .path()
        .join("stock")
        .join(&copy.shard.index.uuid)
        .join("0");
    let index = FsDirectory::open(dir.join("index"));
    let disk: Arc<dyn TranslogDisk> = Arc::new(FsDisk::new(dir.join("translog")).unwrap());
    let (reopened, replayed) = LocalShard::open(
        &index,
        disk,
        Arc::new(Mapping::default()),
        1,
        Box::new(|| 0),
    )
    .unwrap();
    assert_eq!((replayed, reopened.seq_no_stats().local_checkpoint), (0, 4));
}

// AC-5
#[test]
fn phases_for_another_copy_or_term_and_resyncs_are_refused() {
    let root = TempDir::new("stock-replica-refused");
    let primary = Primary::new(4, false);
    let state = state_with(Some("r0"));
    let (stock, _, handlers) = member(&root, &primary, state.clone());
    let copy = assigned("r0");
    assert!(matches!(settle(&stock, &state, &copy), Prepared::Ready));
    stock.open(&state, &copy).unwrap();
    let write = [Item::Index("c0", 4, 1)];
    let to = |allocation_id, primary_term| To {
        allocation_id,
        primary_term,
        global_checkpoint: 3,
    };

    let other = call(
        &handlers,
        BULK_SHARD_REPLICA,
        &bulk_body(to("x9", 1), RefreshPolicy::None, &write),
    )
    .unwrap_err();
    assert_eq!(other.root().kind, Some(ExceptionKind::OpenSearch(11)));
    let old = call(&handlers, REFRESH_REPLICA, &refresh_body(to("r0", 0))).unwrap_err();
    assert!(message(&old).contains("too old"));
    let newer = call(
        &handlers,
        BULK_SHARD_REPLICA,
        &bulk_body(to("r0", 2), RefreshPolicy::None, &write),
    )
    .unwrap_err();
    assert!(message(&newer).contains(PROMOTION_LATER));
    let resync = call(&handlers, RESYNC_REPLICA, &resync_body(TO)).unwrap_err();
    assert!(message(&resync).contains(PROMOTION_LATER));
    assert_eq!(doc(&stock, "c0"), None, "nothing refused was applied");

    // A shard this member does not hold is not held, which a primary
    // ignores on a replica phase.
    stock.close(&copy.shard);
    let gone = call(&handlers, FLUSH_REPLICA, &flush_body(TO, false)).unwrap_err();
    assert_eq!(gone.root().kind, Some(ExceptionKind::OpenSearch(11)));
}
