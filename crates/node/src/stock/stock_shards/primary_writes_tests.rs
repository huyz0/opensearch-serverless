//! A stock primary held here sending each bulk it applied to its
//! replicas: what it sends, how their answers move its global checkpoint,
//! and how a copy that fails the phase is reported and counted.

use std::sync::Arc;

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::map::Set;
use oss_stock_cluster_state::routing::shard::{ShardRouting, state};
use oss_stock_wire::bulk::actions::{BULK_SHARD, BULK_SHARD_PRIMARY, BULK_SHARD_REPLICA};
use oss_stock_wire::bulk::{BulkShardRequest, BulkShardResponse};
use oss_stock_wire::cluster_shard::{FailedShardEntry, actions};
use oss_testkit::TempDir;
use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::write::{BulkRequest, BulkResponse};
use oss_transport::exception::RemoteException;
use oss_transport::server::Handlers;
use oss_transport::stream::Input;

use super::super::committed::Committed;
use super::super::data_plane::{Assigned, Engine, INDEX, Prepared, routing, test_state};
use super::super::shard_actions::{Copy, Member, SearchAsk, Searched, Shards};
use super::peers::PeerCall;
use super::recovery::Recoveries;
use super::recovery_support::{
    LOCAL, Open, Primary, assigned, call, member, opensearch, remote, settle, shard, state_with,
};
use super::replica_support::{Network, Replica, To, primary_bulk_body, shard_bulk_body};
use super::shards::lock;
use super::tests::NoStart;
use super::{StockShards, add_with_shard_actions};

/// The node the replica is on.
const REPLICA_NODE: &str = "rust-2";

/// The shard actions' view of a node holding the primary `a0`.
struct Lead(Arc<StockShards>);

impl Shards for Lead {
    fn copy(&self, _: &oss_stock_wire::shard::ShardId) -> Option<Copy> {
        Some(Copy {
            allocation_id: "a0".into(),
            primary: true,
            primary_term: 1,
        })
    }

    fn bulk(&self, request: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        self.0.bulk(request)
    }

    fn get(&self, request: &GetRequest) -> Result<GetResponse, RemoteException> {
        self.0.get(request)
    }

    fn search(&self, ask: &SearchAsk<'_>) -> Result<Arc<dyn Searched>, RemoteException> {
        self.0.search(ask)
    }
}

/// The node `id`, a copy of the manager's.
fn add_node(state: &mut ClusterState, id: &str) {
    let manager = state.nodes.cluster_manager.clone().unwrap();
    let mut node = state.nodes.nodes.get(&manager).unwrap().clone();
    node.id = id.to_owned();
    node.name = id.to_owned();
    node.ephemeral_id = format!("{id}-ephemeral");
    state.nodes.nodes.insert(id.to_owned(), node);
}

/// The primary `a0` started here and `replica` beside it, in sync when
/// `in_sync`.
fn lead_state(replica: Option<ShardRouting>, in_sync: &[&str]) -> ClusterState {
    let mut state = test_state(1, LOCAL, &[(0, true, state::STARTED, "a0")]);
    add_node(&mut state, REPLICA_NODE);
    let mut index = state.routing_table.indices.get(INDEX).unwrap().clone();
    let mut table = index.shards.get(&0).unwrap().clone();
    table.shards.extend(replica);
    index.shards.insert(0, table);
    state.routing_table.indices.insert(INDEX.to_owned(), index);
    let mut metadata = state.metadata.indices.get(INDEX).unwrap().clone();
    let ids = in_sync.iter().map(|&id| id.to_owned()).collect();
    metadata
        .in_sync_allocation_ids
        .insert(0, Set::from_vec(ids));
    state.metadata.indices.insert(INDEX.to_owned(), metadata);
    state
}

/// The replica `r1` started on the other node, in sync.
fn with_replica() -> ClusterState {
    lead_state(
        Some(routing(REPLICA_NODE, false, state::STARTED, "r1")),
        &["a0", "r1"],
    )
}

/// A node leading `a0` over `state`, its network `network`: the engine
/// and its handlers.
fn leader(
    root: &TempDir,
    state: ClusterState,
    network: &Arc<Network>,
) -> (Arc<StockShards>, Handlers) {
    let committed = Arc::new(Committed::default());
    committed.applied(Arc::new(state.clone()));
    let recoveries = Arc::new(Recoveries::new(
        committed,
        LOCAL.into(),
        (Arc::new(NoStart), Arc::clone(network) as Arc<dyn PeerCall>),
    ));
    let stock = Arc::new(StockShards::new(
        root.path().join("primary"),
        LOCAL.into(),
        Arc::new(Open),
        recoveries,
    ));
    let copy = Assigned {
        copy: Copy {
            allocation_id: "a0".into(),
            primary: true,
            primary_term: 1,
        },
        recovery: "new shard recovery",
        ..assigned("a0")
    };
    stock.open(&state, &copy).unwrap();
    let mut handlers = Handlers::new();
    add_with_shard_actions(
        &mut handlers,
        Arc::new(Lead(Arc::clone(&stock))),
        Member::default(),
        Some(&stock),
    );
    (stock, handlers)
}

/// A Rust replica `r1` recovered empty: its engine and handlers.
fn replica(root: &TempDir) -> (Arc<StockShards>, Handlers) {
    let source = Primary::new(0, false);
    let state = state_with(Some("r1"));
    let (stock, _, handlers) = member(root, &source, state.clone());
    let copy = assigned("r1");
    assert!(matches!(settle(&stock, &state, &copy), Prepared::Ready));
    stock.open(&state, &copy).unwrap();
    (stock, handlers)
}

fn bulk(handlers: &Handlers, ids: &[&str]) -> Result<BulkShardResponse, RemoteException> {
    let answer = call(handlers, BULK_SHARD, &shard_bulk_body(ids))?;
    Ok(BulkShardResponse::read(&mut Input::new(&answer)).unwrap())
}

fn global_checkpoint(stock: &StockShards) -> i64 {
    let slot = stock.slot(&shard()).unwrap();
    lock(&slot)
        .with(|s| s.seq_no_stats().global_checkpoint)
        .unwrap()
}

fn seq_no(stock: &StockShards, id: &str) -> Option<i64> {
    let got = stock
        .get(&GetRequest {
            index: INDEX.into(),
            shard: 0,
            id: id.into(),
            realtime: true,
            ..GetRequest::default()
        })
        .unwrap();
    got.found.then_some(got.seq_no)
}

/// The failures the manager was asked to apply.
fn reported(network: &Network) -> Vec<FailedShardEntry> {
    network
        .sent(actions::FAILURE)
        .iter()
        .map(|(_, body)| FailedShardEntry::read(&mut Input::new(body)).unwrap())
        .collect()
}

// AC-1, AC-2, AC-3
#[test]
fn a_primary_sends_each_bulk_to_its_replica_and_follows_its_checkpoint() {
    let root = TempDir::new("stock-primary-writes");
    let (copy, replica_handlers) = replica(&root);
    let network = Network::new(Replica::Takes(replica_handlers), false);
    let (primary, handlers) = leader(&root, with_replica(), &network);

    let first = bulk(&handlers, &["d0", "d1"]).unwrap();
    assert_eq!(
        (first.shard_info.total, first.shard_info.successful),
        (2, 2)
    );
    assert!(first.shard_info.failures.is_empty());
    for item in &first.items {
        let written = item.response.as_ref().unwrap();
        assert_eq!(written.shard_info, first.shard_info, "each item's info");
    }
    // The replica holds each document at the primary's number.
    assert_eq!(seq_no(&copy, "d0"), seq_no(&primary, "d0"));
    assert_eq!(seq_no(&copy, "d1"), Some(1));
    // Both copies processed 0 and 1: the primary's global checkpoint.
    assert_eq!(global_checkpoint(&primary), 1);

    bulk(&handlers, &["d2"]).unwrap();
    let sent = network.sent(BULK_SHARD_REPLICA);
    assert_eq!(sent.len(), 2);
    assert!(sent.iter().all(|(to, _)| to == REPLICA_NODE));
    let second = BulkShardRequest::read_replica(&mut Input::new(&sent[1].1)).unwrap();
    assert_eq!(second.target_allocation_id, "r1");
    assert_eq!(second.primary_term, 1);
    let checkpoints = second.replica.unwrap();
    assert_eq!(
        checkpoints.global_checkpoint, 1,
        "the checkpoint the first reached"
    );
    let item = second.request.items[0].as_ref().unwrap();
    let result = item
        .primary_response
        .as_ref()
        .unwrap()
        .response
        .as_ref()
        .unwrap();
    assert_eq!(
        (result.id.as_str(), result.seq_no, result.primary_term),
        ("d2", 2, 1)
    );
    assert_eq!(global_checkpoint(&primary), 2);
    assert!(reported(&network).is_empty());
}

// AC-4
#[test]
fn a_replica_that_fails_the_phase_is_reported_stale_and_counted() {
    let root = TempDir::new("stock-primary-fails");
    let network = Network::new(Replica::Fails(remote(14, "the replica broke")), false);
    let (_, handlers) = leader(&root, with_replica(), &network);

    let answer = bulk(&handlers, &["d0"]).unwrap();
    assert_eq!(
        (answer.shard_info.total, answer.shard_info.successful),
        (2, 1)
    );
    let failure = &answer.shard_info.failures[0];
    assert_eq!(failure.node.as_deref(), Some(REPLICA_NODE));
    assert!(!failure.primary);
    let reports = reported(&network);
    assert_eq!(reports.len(), 1);
    let report = &reports[0];
    let state = with_replica();
    let manager = state.nodes.cluster_manager.as_deref().unwrap();
    assert_eq!(
        network.sent(actions::FAILURE)[0].0,
        manager,
        "to the manager"
    );
    assert_eq!(report.allocation_id, "r1");
    assert_eq!(report.primary_term, 1);
    assert!(report.mark_as_stale);
    assert!(
        report.message.contains(BULK_SHARD_REPLICA),
        "{}",
        report.message
    );
    assert!(report.failure.is_some());
}

// AC-4
#[test]
fn a_replica_not_there_is_reported_but_not_listed_a_failure() {
    let root = TempDir::new("stock-primary-gone");
    let network = Network::new(Replica::Fails(opensearch(11)), false);
    let (_, handlers) = leader(&root, with_replica(), &network);

    let answer = bulk(&handlers, &["d0"]).unwrap();
    assert_eq!(
        (answer.shard_info.total, answer.shard_info.successful),
        (2, 1)
    );
    assert!(answer.shard_info.failures.is_empty());
    assert_eq!(reported(&network).len(), 1);
}

// AC-5
#[test]
fn a_bulk_whose_failed_copy_the_manager_does_not_take_is_refused() {
    let root = TempDir::new("stock-primary-unreported");
    let network = Network::new(Replica::Fails(remote(14, "the replica broke")), true);
    let (_, handlers) = leader(&root, with_replica(), &network);

    let refused = bulk(&handlers, &["d0"]).unwrap_err();
    let message = refused.root().message.clone().unwrap_or_default();
    assert!(message.contains("did not fail replica [r1]"), "{message}");
}

// AC-6
#[test]
fn copies_not_tracked_are_counted_and_skipped() {
    let root = TempDir::new("stock-primary-skips");
    let network = Network::new(Replica::Fails(remote(14, "never sent")), false);
    // A replica still recovering, which the primary does not track yet.
    let recovering = routing(REPLICA_NODE, false, state::INITIALIZING, "r1");
    let (primary, handlers) = leader(&root, lead_state(Some(recovering), &["a0"]), &network);

    let answer = bulk(&handlers, &["d0", "d1"]).unwrap();
    assert_eq!(
        (answer.shard_info.total, answer.shard_info.successful),
        (2, 1)
    );
    assert!(network.sent(BULK_SHARD_REPLICA).is_empty());
    // The only copy in sync: the checkpoint is the primary's own.
    assert_eq!(global_checkpoint(&primary), 1);

    // An unassigned copy is counted too; with none, the primary alone.
    let unassigned = ShardRouting {
        current_node_id: None,
        state: state::UNASSIGNED,
        allocation_id: None,
        ..routing(REPLICA_NODE, false, state::STARTED, "r1")
    };
    for (replica, total) in [(Some(unassigned), 2), (None, 1)] {
        let root = TempDir::new("stock-primary-unassigned");
        let (_, handlers) = leader(&root, lead_state(replica, &["a0"]), &network);
        let answer = bulk(&handlers, &["d0"]).unwrap();
        assert_eq!(
            (answer.shard_info.total, answer.shard_info.successful),
            (total, 1)
        );
    }
    assert!(network.sent(BULK_SHARD_REPLICA).is_empty());
}

// AC-1, AC-2: the primary phase a Java coordinator sends replicates too.
#[test]
fn the_primary_phase_replicates_as_the_hop_does() {
    let root = TempDir::new("stock-primary-phase");
    let (copy, replica_handlers) = replica(&root);
    let network = Network::new(Replica::Takes(replica_handlers), false);
    let (_, handlers) = leader(&root, with_replica(), &network);
    let to = To {
        allocation_id: "a0",
        primary_term: 1,
        global_checkpoint: -2,
    };
    let answer = call(
        &handlers,
        BULK_SHARD_PRIMARY,
        &primary_bulk_body(to, &["p0"]),
    )
    .unwrap();
    let answer = BulkShardResponse::read(&mut Input::new(&answer)).unwrap();
    assert_eq!(
        (answer.shard_info.total, answer.shard_info.successful),
        (2, 2)
    );
    assert_eq!(seq_no(&copy, "p0"), Some(0));
}

// AC-4: failures the transport does not write as they came are still
// reported and answered.
#[test]
fn a_replica_unreached_or_closed_is_reported_and_answered() {
    let root = TempDir::new("stock-primary-unreached");
    let network = Network::new(Replica::Fails(remote(14, "never sent")), false);
    // The replica's node is not in the applied state.
    let gone = routing("rust-3", false, state::STARTED, "r1");
    let (_, handlers) = leader(&root, lead_state(Some(gone), &["a0", "r1"]), &network);
    let answer = bulk(&handlers, &["d0"]).unwrap();
    assert_eq!(
        (answer.shard_info.total, answer.shard_info.successful),
        (2, 1)
    );
    assert_eq!(answer.shard_info.failures.len(), 1);
    assert!(network.sent(BULK_SHARD_REPLICA).is_empty());
    assert_eq!(reported(&network)[0].allocation_id, "r1");

    // A closed shard (an illegal shard state, its own fields not written).
    let root = TempDir::new("stock-primary-closed");
    let network = Network::new(Replica::Fails(opensearch(23)), false);
    let (_, handlers) = leader(&root, with_replica(), &network);
    let answer = bulk(&handlers, &["d0"]).unwrap();
    assert_eq!(answer.shard_info.successful, 1);
    assert!(reported(&network)[0].failure.is_some());
}

// AC-5: every failed copy is reported before the refusal.
#[test]
fn every_failed_copy_is_reported_before_the_bulk_is_refused() {
    let root = TempDir::new("stock-primary-two");
    let network = Network::new(Replica::Fails(remote(14, "the replica broke")), true);
    let mut state = with_replica();
    add_node(&mut state, "rust-3");
    let mut index = state.routing_table.indices.get(INDEX).unwrap().clone();
    let mut table = index.shards.get(&0).unwrap().clone();
    table
        .shards
        .push(routing("rust-3", false, state::STARTED, "r2"));
    index.shards.insert(0, table);
    state.routing_table.indices.insert(INDEX.to_owned(), index);
    let mut metadata = state.metadata.indices.get(INDEX).unwrap().clone();
    let ids = ["a0", "r1", "r2"].map(str::to_owned).to_vec();
    metadata
        .in_sync_allocation_ids
        .insert(0, Set::from_vec(ids));
    state.metadata.indices.insert(INDEX.to_owned(), metadata);
    let (_, handlers) = leader(&root, state, &network);

    assert!(bulk(&handlers, &["d0"]).is_err());
    assert_eq!(network.sent(BULK_SHARD_REPLICA).len(), 2, "sent to both");
    let asked: std::collections::BTreeSet<_> = reported(&network)
        .into_iter()
        .map(|r| r.allocation_id)
        .collect();
    assert_eq!(asked, ["r1", "r2"].map(str::to_owned).into());
}

// AC-7
#[test]
fn an_in_sync_copy_no_longer_assigned_is_marked_stale_first() {
    let root = TempDir::new("stock-primary-stale");
    let network = Network::new(Replica::Fails(remote(14, "never sent")), false);
    let (_, handlers) = leader(&root, lead_state(None, &["a0", "r9"]), &network);
    let answer = bulk(&handlers, &["d0"]).unwrap();
    assert_eq!(
        (answer.shard_info.total, answer.shard_info.successful),
        (1, 1)
    );
    let reports = reported(&network);
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].allocation_id, "r9");
    assert!(reports[0].mark_as_stale && reports[0].failure.is_none());

    // The manager not taking it refuses the bulk.
    let root = TempDir::new("stock-primary-stale-refused");
    let network = Network::new(Replica::Fails(remote(14, "never sent")), true);
    let (_, handlers) = leader(&root, lead_state(None, &["a0", "r9"]), &network);
    assert!(bulk(&handlers, &["d0"]).is_err());
}
