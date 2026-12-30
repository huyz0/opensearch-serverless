//! A stock replica held here following a primary promoted on another
//! node: the newer term taken, the copy reset to its global checkpoint
//! when it holds operations above it, and the new primary's resync
//! applied.

use oss_stock_wire::bulk::actions::BULK_SHARD_REPLICA;
use oss_stock_wire::bulk::{RefreshPolicy, ReplicaResponse};
use oss_stock_wire::replication::Operation;
use oss_stock_wire::replication::actions::RESYNC_REPLICA;
use oss_stock_wire::replication::operation::IndexOp;
use oss_testkit::TempDir;
use oss_transport::actions::read::GetRequest;
use oss_transport::stream::Input;

use super::super::data_plane::{Engine, INDEX, Prepared};
use super::super::shard_actions::broadcast::REFRESH_REPLICA;
use super::StockShards;
use super::primary_writes_tests::{leader, with_replica};
use super::recovery_support::{Primary, assigned, call, member, remote, settle, state_with};
use super::replica_support::{Item, Network, Replica, To, bulk_body, refresh_body, resync_body};
use super::shards::lock;

const fn to(primary_term: i64) -> To<'static> {
    To {
        allocation_id: "r0",
        primary_term,
        global_checkpoint: 3,
    }
}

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

fn indexed(id: &str, seq_no: i64, primary_term: i64) -> Operation {
    Operation::Index(IndexOp {
        id: id.to_owned(),
        source: br#"{"n":1}"#.to_vec(),
        routing: None,
        version: 1,
        auto_generated_id_timestamp: -1,
        seq_no,
        primary_term,
    })
}

/// A replica recovered from a primary of 4 documents, open.
fn replica(root: &TempDir) -> (std::sync::Arc<StockShards>, oss_transport::server::Handlers) {
    let primary = Primary::new(4, false);
    let state = state_with(Some("r0"));
    let (stock, _, handlers) = member(root, &primary, state.clone());
    let copy = assigned("r0");
    assert!(matches!(settle(&stock, &state, &copy), Prepared::Ready));
    stock.open(&state, &copy).unwrap();
    (stock, handlers)
}

// AC-3, AC-4
#[test]
fn a_replica_follows_a_primary_promoted_elsewhere_and_takes_its_resync() {
    let root = TempDir::new("stock-replica-follow");
    let (stock, handlers) = replica(&root);
    // The index sets no `index.knn`: its copies write exact-only vectors,
    // recovered and reset alike.
    let exact = |stock: &StockShards| {
        let slot = stock.slot(&assigned("r0").shard).unwrap();
        let schema = lock(&slot).with(|s| s.schema()).unwrap();
        !schema.format.index_knn
    };
    assert!(
        exact(&stock),
        "a recovered copy writes by its index's settings"
    );
    // The old primary's writes 4 and 5, above the global checkpoint 3.
    let old = bulk_body(
        to(1),
        RefreshPolicy::None,
        &[Item::Index("c0", 4, 1), Item::Index("c1", 5, 1)],
    );
    assert_eq!(
        read(&call(&handlers, BULK_SHARD_REPLICA, &old).unwrap()).local_checkpoint,
        5
    );

    // The new primary of term 2 resyncs from 4: its own 4, nothing at 5.
    let resync = resync_body(to(2), 3, vec![indexed("n4", 4, 2)]);
    let answer = read(&call(&handlers, RESYNC_REPLICA, &resync).unwrap());
    assert_eq!(answer.local_checkpoint, 4);
    assert_eq!(doc(&stock, "n4"), Some((4, 1)));
    assert_eq!(doc(&stock, "c0"), None, "reset to the global checkpoint");
    assert_eq!(doc(&stock, "c1"), None);
    assert_eq!(doc(&stock, "a3"), Some((3, 1)), "below it stays");
    assert!(exact(&stock), "a reset copy keeps what it writes by");

    let slot = stock.slot(&assigned("r0").shard).unwrap();
    let (term, logged) = lock(&slot)
        .with(|s| {
            let mut snapshot = s.translog_snapshot(4, 5).unwrap();
            let mut ops = Vec::new();
            while let Some(op) = snapshot.next().unwrap() {
                ops.push((op.seq_no(), op.primary_term()));
            }
            (s.shard().primary_term(), ops)
        })
        .unwrap();
    assert_eq!(term, 2);
    assert_eq!(logged, [(4, 2)], "the old term's operations are trimmed");

    // The old primary is now too old.
    let stale = call(&handlers, BULK_SHARD_REPLICA, &old).unwrap_err();
    assert!(
        stale.root().message.as_deref().unwrap().contains("too old"),
        "{stale:?}"
    );
}

// AC-5
#[test]
fn a_replica_with_nothing_above_its_checkpoint_only_takes_the_term() {
    let root = TempDir::new("stock-replica-follow-term");
    let (stock, handlers) = replica(&root);
    let answer = read(&call(&handlers, REFRESH_REPLICA, &refresh_body(to(2))).unwrap());
    assert_eq!(answer.local_checkpoint, 3);
    let slot = stock.slot(&assigned("r0").shard).unwrap();
    assert_eq!(lock(&slot).with(|s| s.shard().primary_term()), Some(2));
    assert_eq!(doc(&stock, "a3"), Some((3, 1)));
    // An empty resync, as a new primary with nothing to resync sends.
    let resync = resync_body(to(2), 3, Vec::new());
    assert_eq!(
        read(&call(&handlers, RESYNC_REPLICA, &resync).unwrap()).local_checkpoint,
        3
    );
}

// AC-6
#[test]
fn a_primary_held_here_does_not_follow_a_newer_term_as_a_replica() {
    let root = TempDir::new("stock-replica-follow-primary");
    let network = Network::new(Replica::Fails(remote(14, "unused")), false);
    let (stock, handlers) = leader(&root, with_replica(), &network);
    let newer = To {
        allocation_id: "a0",
        primary_term: 2,
        global_checkpoint: -1,
    };
    let refused = call(&handlers, REFRESH_REPLICA, &refresh_body(newer)).unwrap_err();
    assert!(
        refused
            .root()
            .message
            .as_deref()
            .unwrap()
            .contains("a primary takes no replica phase"),
        "{refused:?}"
    );
    let slot = stock.slot(&assigned("a0").shard).unwrap();
    assert_eq!(lock(&slot).with(|s| s.shard().primary_term()), Some(1));
}

// AC-10
#[test]
fn the_new_primarys_first_write_follows_and_its_resync_keeps_it() {
    let root = TempDir::new("stock-replica-follow-write");
    let (stock, handlers) = replica(&root);
    let old = bulk_body(to(1), RefreshPolicy::None, &[Item::Index("c0", 4, 1)]);
    call(&handlers, BULK_SHARD_REPLICA, &old).unwrap();
    // The new primary's own write at 5, under term 2, comes before its
    // resync of 4: the copy resets, then takes the write.
    let first = bulk_body(to(2), RefreshPolicy::None, &[Item::Index("n5", 5, 1)]);
    call(&handlers, BULK_SHARD_REPLICA, &first).unwrap();
    assert_eq!(doc(&stock, "c0"), None, "reset to the global checkpoint");
    let resync = resync_body(to(2), 3, vec![indexed("n4", 4, 2)]);
    let answer = read(&call(&handlers, RESYNC_REPLICA, &resync).unwrap());
    assert_eq!(answer.local_checkpoint, 5);
    assert_eq!(
        doc(&stock, "n5"),
        Some((5, 1)),
        "the trim keeps the new term's"
    );
    assert_eq!(doc(&stock, "n4"), Some((4, 1)));
}

/// The translog directory of the one copy under `root`.
fn translog_dir(root: &std::path::Path) -> Option<std::path::PathBuf> {
    for entry in std::fs::read_dir(root).ok()?.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n == "translog") {
                return Some(path);
            }
            if let Some(found) = translog_dir(&path) {
                return Some(found);
            }
        }
    }
    None
}

// AC-9
#[test]
fn a_failed_reset_fails_the_copy_and_lets_it_go() {
    let root = TempDir::new("stock-replica-follow-fails");
    let (stock, handlers) = replica(&root);
    let old = bulk_body(to(1), RefreshPolicy::None, &[Item::Index("c0", 4, 1)]);
    call(&handlers, BULK_SHARD_REPLICA, &old).unwrap();
    // The translog is gone from the disk: the copy reopened at its
    // checkpoint finds none.
    let translog = translog_dir(root.path()).expect("a translog");
    std::fs::remove_dir_all(&translog).unwrap();
    let refused = call(&handlers, REFRESH_REPLICA, &refresh_body(to(2))).unwrap_err();
    assert_eq!(
        refused.root().kind,
        Some(oss_transport::exception::ExceptionKind::Jdk(14)),
        "{refused:?}"
    );
    assert!(stock.slot(&assigned("r0").shard).is_none(), "let go");
    let lost = stock.take_lost();
    assert_eq!(lost.len(), 1, "recorded for the data plane to report");
    assert_eq!(lost[0].allocation_id, "r0");
    assert!(lost[0].reason.contains("primary term transition"));
    let after = call(&handlers, REFRESH_REPLICA, &refresh_body(to(2))).unwrap_err();
    assert_eq!(
        after.root().kind,
        Some(oss_transport::exception::ExceptionKind::OpenSearch(11)),
        "{after:?}"
    );
}

#[test]
fn a_replica_phase_that_fails_the_engine_lets_the_copy_go() {
    let root = TempDir::new("stock-replica-phase-fails");
    let (stock, handlers) = replica(&root);
    let old = bulk_body(to(1), RefreshPolicy::None, &[Item::Index("c0", 4, 1)]);
    call(&handlers, BULK_SHARD_REPLICA, &old).unwrap();
    // A flush rolls the translog into a directory no longer there.
    let translog = translog_dir(root.path()).expect("a translog");
    std::fs::remove_dir_all(&translog).unwrap();
    let flush = super::replica_support::flush_body(to(1), true);
    call(
        &handlers,
        super::super::shard_actions::broadcast::FLUSH_REPLICA,
        &flush,
    )
    .unwrap_err();
    assert!(stock.slot(&assigned("r0").shard).is_none(), "let go");
    let lost = stock.take_lost();
    assert_eq!(lost.len(), 1, "{lost:?}");
    assert_eq!(lost[0].allocation_id, "r0");
}
