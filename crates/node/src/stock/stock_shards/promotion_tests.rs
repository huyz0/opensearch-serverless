//! A stock replica held here promoted to primary: the new term, the gaps
//! filled, the resync its other copies get, and a copy failing it.

use std::sync::Arc;

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::map::Set;
use oss_stock_cluster_state::routing::shard::state;
use oss_stock_wire::bulk::actions::BULK_SHARD_REPLICA;
use oss_stock_wire::bulk::{RefreshPolicy, ReplicaResponse};
use oss_stock_wire::replication::actions::RESYNC_REPLICA;
use oss_stock_wire::replication::{Operation, ResyncReplicationRequest, read_concrete};
use oss_testkit::TempDir;
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Handlers, Request};
use oss_transport::stream::{Input, Output};

use super::super::committed::Committed;
use super::super::data_plane::{Assigned, Engine, INDEX, Prepared, routing, test_state};
use super::super::shard_actions::Copy;
use super::super::shard_actions::broadcast::REFRESH_REPLICA;
use super::add_handlers;
use super::peers::PeerCall;
use super::primary_writes_tests::{REPLICA_NODE, add_node, reported};
use super::recovery::{Recoveries, StartCall};
use super::recovery_support::{LOCAL, Open, Primary, assigned, call, remote, settle, state_with};
use super::replica_support::{Item, Network, Replica, To, bulk_body, refresh_body};
use super::shards::{StockShards, lock};

/// A copy that answers a resync batch at this local checkpoint.
pub(super) struct Resynced(pub(super) i64);

impl Handler for Resynced {
    fn handle(&self, _: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let answer = ReplicaResponse {
            local_checkpoint: self.0,
            global_checkpoint: 0,
        };
        answer.write(out).map_err(|e| remote(14, &e.to_string()))
    }
}

/// A replica `r1` recovered empty here, its peers `network`, and its
/// handlers.
pub(super) fn recovered(
    root: &TempDir,
    network: &Arc<Network>,
) -> (Arc<StockShards>, Arc<Committed>, Handlers) {
    let source = Primary::new(0, false);
    let state = state_with(Some("r1"));
    let committed = Arc::new(Committed::default());
    committed.applied(Arc::new(state.clone()));
    let recoveries = Arc::new(Recoveries::new(
        Arc::clone(&committed),
        LOCAL.into(),
        (
            Arc::clone(&source) as Arc<dyn StartCall>,
            Arc::clone(network) as Arc<dyn PeerCall>,
        ),
    ));
    let stock = Arc::new(StockShards::new(
        root.path().join("stock"),
        LOCAL.into(),
        Arc::new(Open),
        recoveries,
    ));
    let mut handlers = Handlers::new();
    add_handlers(&mut handlers, Some(&stock));
    *source.handlers.lock().unwrap() = Some(handlers.clone());
    let copy = assigned("r1");
    assert!(matches!(settle(&stock, &state, &copy), Prepared::Ready));
    stock.open(&state, &copy).unwrap();
    (stock, committed, handlers)
}

/// A replica `r1` recovered empty here, holding nothing.
fn holding_nothing(root: &TempDir, network: &Arc<Network>) -> (Arc<StockShards>, Arc<Committed>) {
    let (stock, committed, _) = recovered(root, network);
    (stock, committed)
}

/// A replica `r1` recovered empty here, its peers `network`, holding the
/// operations 0, 1 and 3 of term 1 with the global checkpoint at 0.
fn holding(root: &TempDir, network: &Arc<Network>) -> (Arc<StockShards>, Arc<Committed>) {
    let (stock, committed, _) = holding_with_handlers(root, network);
    (stock, committed)
}

/// [`holding`], with the member's handlers.
fn holding_with_handlers(
    root: &TempDir,
    network: &Arc<Network>,
) -> (Arc<StockShards>, Arc<Committed>, Handlers) {
    let (stock, committed, handlers) = recovered(root, network);
    // The global checkpoint a replica phase carries is taken before its
    // operations: the second's 0 is below the copy's checkpoint by then.
    for (global_checkpoint, items) in [
        (-1, &[Item::Index("a", 0, 1), Item::Index("b", 1, 1)][..]),
        (0, &[Item::Index("d", 3, 1)][..]),
    ] {
        let to = To {
            allocation_id: "r1",
            primary_term: 1,
            global_checkpoint,
        };
        let body = bulk_body(to, RefreshPolicy::None, items);
        call(&handlers, BULK_SHARD_REPLICA, &body).unwrap();
    }
    (stock, committed, handlers)
}

/// `r1` the primary here at term 2, `r2` a started replica on the other
/// node, both in sync, applied to `committed`.
pub(super) fn promoted_state(committed: &Committed) -> (ClusterState, Assigned) {
    let mut state = test_state(2, LOCAL, &[(0, true, state::STARTED, "r1")]);
    add_node(&mut state, REPLICA_NODE);
    let mut index =
        std::sync::Arc::unwrap_or_clone(state.routing_table.indices.get(INDEX).unwrap().clone());
    let mut table = index.shards.get(&0).unwrap().clone();
    table
        .shards
        .push(routing(REPLICA_NODE, false, state::STARTED, "r2"));
    index.shards.insert(0, table);
    state
        .routing_table
        .indices
        .insert_shared(INDEX.to_owned(), index);
    let mut metadata =
        std::sync::Arc::unwrap_or_clone(state.metadata.indices.get(INDEX).unwrap().clone());
    let ids = vec!["r1".to_owned(), "r2".to_owned()];
    metadata
        .in_sync_allocation_ids
        .insert(0, Set::from_vec(ids));
    state
        .metadata
        .indices
        .insert_shared(INDEX.to_owned(), metadata);
    committed.applied(Arc::new(state.clone()));
    let copy = Assigned {
        copy: Copy {
            allocation_id: "r1".into(),
            primary: true,
            primary_term: 2,
        },
        ..assigned("r1")
    };
    (state, copy)
}

fn resyncs(network: &Network) -> Vec<(String, ResyncReplicationRequest, String, i64)> {
    network
        .sent(RESYNC_REPLICA)
        .into_iter()
        .map(|(to, body)| {
            let c = read_concrete(&mut Input::new(&body), true, ResyncReplicationRequest::read)
                .unwrap();
            (to, c.request, c.target_allocation_id, c.primary_term)
        })
        .collect()
}

// AC-1, AC-2, AC-3
#[test]
fn a_promoted_replica_fills_its_gaps_and_resyncs_its_copies() {
    let root = TempDir::new("stock-promotion");
    let mut handlers = Handlers::new();
    handlers.insert(RESYNC_REPLICA.to_owned(), Arc::new(Resynced(3)));
    let network = Network::new(Replica::Takes(handlers), false);
    let (stock, committed) = holding(&root, &network);
    let (state, copy) = promoted_state(&committed);
    let written = |stock: &StockShards| {
        super::shard_state::read(&stock.dir(&copy.shard))
            .unwrap()
            .map(|s| s.primary)
    };
    assert_eq!(written(&stock), Some(false), "a replica's state");
    stock.promote(&state, &copy).unwrap();
    assert_eq!(written(&stock), Some(true), "the promotion is persisted");

    // One operation a batch in tests: three batches, the first trimming.
    let sent = resyncs(&network);
    assert_eq!(sent.len(), 3, "{sent:?}");
    let trims: Vec<i64> = sent
        .iter()
        .map(|(_, r, _, _)| r.trim_above_seq_no)
        .collect();
    assert_eq!(
        trims,
        [0, -2, -2],
        "the first trims above the global checkpoint"
    );
    for (to, _, target, term) in &sent {
        assert_eq!(
            (to.as_str(), target.as_str(), *term),
            (REPLICA_NODE, "r2", 2)
        );
    }
    let mut ops: Vec<(i64, i64, bool)> = sent
        .iter()
        .flat_map(|(_, r, _, _)| r.operations.iter())
        .map(|op| match op {
            Operation::Index(i) => (i.seq_no, i.primary_term, false),
            Operation::Delete(d) => (d.seq_no, d.primary_term, false),
            Operation::NoOp(n) => (n.seq_no, n.primary_term, true),
        })
        .collect();
    // In the translog's order, newest generation first.
    ops.sort_unstable();
    assert_eq!(ops, [(1, 1, false), (2, 2, true), (3, 1, false)]);

    let slot = stock.slot(&copy.shard).unwrap();
    let (stats, term) = lock(&slot)
        .with_primary(|engine, _| (engine.seq_no_stats(), engine.shard().primary_term()))
        .expect("leads its group");
    assert_eq!(term, 2);
    assert_eq!(stats.local_checkpoint, 3);
    assert_eq!(stats.global_checkpoint, 3, "the copy answered at 3");
    assert!(reported(&network).is_empty());

    // Promoted already: nothing more is sent.
    stock.promote(&state, &copy).unwrap();
    assert_eq!(resyncs(&network).len(), 3);
}

// AC-4
#[test]
fn a_copy_failing_the_resync_is_reported_and_kept_in_sync() {
    let root = TempDir::new("stock-promotion-fails");
    let network = Network::new(Replica::Fails(remote(14, "the replica broke")), false);
    let (stock, committed) = holding(&root, &network);
    let (state, copy) = promoted_state(&committed);
    stock.promote(&state, &copy).unwrap();
    // Each batch reports it until a state no longer lists it.
    let failed = reported(&network);
    assert!(!failed.is_empty());
    for entry in &failed {
        assert_eq!(
            (
                entry.allocation_id.as_str(),
                entry.primary_term,
                entry.mark_as_stale
            ),
            ("r2", 2, false)
        );
        assert!(entry.message.contains("resync"), "{}", entry.message);
    }
}

// AC-5
#[test]
fn a_promotion_of_a_copy_not_held_or_another_copy_is_refused() {
    let root = TempDir::new("stock-promotion-other");
    let network = Network::new(Replica::Fails(remote(14, "unused")), false);
    let (stock, committed) = holding(&root, &network);
    let (state, copy) = promoted_state(&committed);
    let other = Assigned {
        copy: Copy {
            allocation_id: "r9".into(),
            ..copy.copy.clone()
        },
        ..copy.clone()
    };
    assert!(stock.promote(&state, &other).is_err());
    let unheld = TempDir::new("stock-promotion-none");
    let (empty, _) = holding(&unheld, &network);
    empty.close(&copy.shard);
    assert!(empty.promote(&state, &copy).is_err());
}

// AC-8
#[test]
fn a_resync_the_manager_does_not_take_fails_the_primary() {
    let root = TempDir::new("stock-promotion-refused");
    let network = Network::new(Replica::Fails(remote(14, "the replica broke")), true);
    let (stock, committed) = holding(&root, &network);
    let (state, copy) = promoted_state(&committed);
    stock.promote(&state, &copy).unwrap();
    let failed: Vec<(String, bool)> = reported(&network)
        .into_iter()
        .map(|e| (e.allocation_id, e.mark_as_stale))
        .collect();
    assert!(failed.contains(&("r2".to_owned(), false)), "{failed:?}");
    assert!(
        failed.contains(&("r1".to_owned(), false)),
        "the primary: {failed:?}"
    );
    assert_eq!(resyncs(&network).len(), 1, "no batch after the failure");
}

// AC-9
#[test]
fn a_copy_with_nothing_above_its_checkpoint_still_sends_its_trim() {
    let root = TempDir::new("stock-promotion-empty");
    let mut handlers = Handlers::new();
    handlers.insert(RESYNC_REPLICA.to_owned(), Arc::new(Resynced(-1)));
    let network = Network::new(Replica::Takes(handlers), false);
    let (stock, committed) = holding_nothing(&root, &network);
    let (state, copy) = promoted_state(&committed);
    stock.promote(&state, &copy).unwrap();
    let sent = resyncs(&network);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1.trim_above_seq_no, -1);
    assert!(sent[0].1.operations.is_empty());
}

// AC-10
#[test]
fn the_members_engine_resyncs_on_a_thread_of_its_own() {
    let root = TempDir::new("stock-promotion-thread");
    let mut handlers = Handlers::new();
    handlers.insert(RESYNC_REPLICA.to_owned(), Arc::new(Resynced(3)));
    let network = Network::new(Replica::Takes(handlers), false);
    let (stock, committed) = holding(&root, &network);
    let (state, copy) = promoted_state(&committed);
    let split = super::split::Split {
        marked: Arc::new(super::super::data_plane::NoBucket),
        stock: Arc::clone(&stock),
    };
    split.promote(&state, &copy).unwrap();
    let written = super::shard_state::read(&stock.dir(&copy.shard)).unwrap();
    assert_eq!(
        written.map(|s| s.primary),
        Some(true),
        "persisted through the split"
    );
    let by = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while resyncs(&network).len() < 3 && std::time::Instant::now() < by {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(resyncs(&network).len(), 3);
}

// stock-replica-follow AC-8
#[test]
fn a_copy_reset_for_another_primary_restores_its_history_when_promoted() {
    let root = TempDir::new("stock-promotion-restore");
    let mut handlers = Handlers::new();
    handlers.insert(RESYNC_REPLICA.to_owned(), Arc::new(Resynced(3)));
    let network = Network::new(Replica::Takes(handlers), false);
    let (stock, committed, member) = holding_with_handlers(&root, &network);
    // A primary of term 2 elsewhere: the copy resets to its checkpoint 0.
    let elsewhere = To {
        allocation_id: "r1",
        primary_term: 2,
        global_checkpoint: 0,
    };
    call(&member, REFRESH_REPLICA, &refresh_body(elsewhere)).unwrap();
    let (state, copy) = promoted_state(&committed);
    let slot = stock.slot(&copy.shard).unwrap();
    let max = lock(&slot).with(|s| s.seq_no_stats().max_seq_no);
    assert_eq!(max, Some(0), "reset to the global checkpoint");

    // That primary failed before its resync: this copy, promoted, gets
    // back operations 1 and 3 from its translog and fills 2.
    let copy = Assigned {
        copy: Copy {
            primary_term: 3,
            ..copy.copy
        },
        ..copy
    };
    stock.promote(&state, &copy).unwrap();
    let stats = lock(&slot).with(|s| s.seq_no_stats()).expect("open");
    assert_eq!((stats.local_checkpoint, stats.max_seq_no), (3, 3));
    let ops: Vec<(i64, i64, bool)> = resyncs(&network)
        .iter()
        .flat_map(|(_, r, _, _)| r.operations.iter())
        .map(|op| match op {
            Operation::Index(i) => (i.seq_no, i.primary_term, false),
            Operation::Delete(d) => (d.seq_no, d.primary_term, false),
            Operation::NoOp(n) => (n.seq_no, n.primary_term, true),
        })
        .collect();
    assert!(ops.contains(&(1, 1, false)), "{ops:?}");
    assert!(ops.contains(&(3, 1, false)), "{ops:?}");
}
