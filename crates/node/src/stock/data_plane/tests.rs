//! Tests of the data plane: each applied state opened, reported and closed
//! through a scripted engine and reporter.

use std::path::Path;
use std::sync::{Arc, Mutex};

use oss_stock_cluster_state::routing::IndexShardRoutingTable;
use oss_stock_cluster_state::routing::recovery::RecoverySource;
use oss_stock_cluster_state::routing::shard::{AllocationId, ShardRouting, state};
use oss_stock_cluster_state::{ClusterState, WireCtx};
use oss_stock_wire::cluster_shard::{FailedShardEntry, StartedShardEntry};
use oss_stock_wire::shard::ShardId;
use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::write::{BulkRequest, BulkResponse};
use oss_transport::exception::RemoteException;
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::Input;
use oss_transport::version::WireVersion;

use super::super::shard_actions::Shards;
use super::engine::{Engine, Held, NO_BUCKET, NoBucket};
use super::plan::{Assigned, Ledger};
use super::report::{FAILURE, OPEN_FAILED, Reporter, STARTED};
use super::{Plane, add_handlers};

/// The index the recorded state holds.
pub(crate) const INDEX: &str = "logs";

/// One copy of `logs` placed on the local node: shard, primary, routing
/// state, allocation id.
pub(crate) type Placed<'a> = (i32, bool, u8, &'a str);

#[allow(clippy::disallowed_methods, reason = "a test reads its fixture whole")]
fn recorded() -> ClusterState {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../stock-cluster-state/tests/fixtures/3.10.0/single-node/state-15.bin");
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let customs = oss_stock_cluster_state::customs::registry();
    ClusterState::from_bytes(&bytes, &WireCtx::new(WireVersion::SHELL, &customs).unwrap()).unwrap()
}

/// The recorded single-node state holding `logs`, at `version`, with the
/// node `local` beside the Java manager and `placed` copies of `logs` on
/// it: each shard named replaces its recorded copies.
pub(crate) fn test_state(version: i64, local: &str, placed: &[Placed<'_>]) -> ClusterState {
    let mut state = recorded();
    state.version = version;
    let manager = state.nodes.cluster_manager.clone().unwrap();
    let mut node = state.nodes.nodes.get(&manager).unwrap().clone();
    node.id = local.to_owned();
    node.name = local.to_owned();
    node.ephemeral_id = format!("{local}-ephemeral");
    state.nodes.nodes.insert(local.to_owned(), node);
    let mut shards: Vec<i32> = placed.iter().map(|p| p.0).collect();
    shards.dedup();
    let index = state.routing_table.indices.get(INDEX).unwrap().clone();
    let mut index = index;
    for shard in shards {
        let copies = placed
            .iter()
            .filter(|p| p.0 == shard)
            .map(|&(_, primary, at, id)| routing(local, primary, at, id))
            .collect();
        index.shards.insert(
            shard,
            IndexShardRoutingTable {
                shard_id: shard,
                shards: copies,
            },
        );
    }
    state.routing_table.indices.insert(INDEX.to_owned(), index);
    state
}

fn routing(local: &str, primary: bool, at: u8, id: &str) -> ShardRouting {
    let initializing = at == state::INITIALIZING;
    ShardRouting {
        current_node_id: Some(local.to_owned()),
        relocating_node_id: None,
        primary,
        search_only: false,
        state: at,
        recovery_source: initializing.then_some(if primary {
            RecoverySource::EmptyStore
        } else {
            RecoverySource::Peer
        }),
        unassigned_info: None,
        allocation_id: Some(AllocationId {
            id: id.to_owned(),
            relocation_id: None,
            split_child_ids: None,
            parent_id: None,
        }),
        expected_shard_size: initializing.then_some(0),
    }
}

/// An engine that opens what it is told to and records each call.
#[derive(Default)]
pub(crate) struct Scripted {
    pub(crate) refuse: Mutex<Option<String>>,
    pub(crate) calls: Mutex<Vec<String>>,
}

impl Scripted {
    fn log(&self, call: String) {
        self.calls.lock().unwrap().push(call);
    }
}

impl Engine for Scripted {
    fn open(&self, _: &ClusterState, a: &Assigned) -> Result<(), String> {
        self.log(format!(
            "open {} {} {}",
            a.shard.id, a.copy.primary, a.copy.allocation_id
        ));
        self.refuse.lock().unwrap().clone().map_or(Ok(()), Err)
    }

    fn promote(&self, _: &ClusterState, a: &Assigned) -> Result<(), String> {
        self.log(format!("promote {} {}", a.shard.id, a.copy.allocation_id));
        self.refuse.lock().unwrap().clone().map_or(Ok(()), Err)
    }

    fn close(&self, shard: &ShardId) {
        self.log(format!("close {}", shard.id));
    }

    fn bulk(&self, _: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        Err(RemoteException::default())
    }

    fn get(&self, _: &GetRequest) -> Result<GetResponse, RemoteException> {
        Err(RemoteException::default())
    }
}

/// A reporter that records each report, failing while told to.
#[derive(Default)]
pub(crate) struct Recorder {
    pub(crate) down: Mutex<bool>,
    pub(crate) sent: Mutex<Vec<(String, &'static str, Vec<u8>)>>,
}

impl Reporter for Recorder {
    fn send(&self, to: &DiscoveryNode, action: &'static str, body: &[u8]) -> Result<(), String> {
        if *self.down.lock().unwrap() {
            return Err("connection refused".to_owned());
        }
        self.sent
            .lock()
            .unwrap()
            .push((to.id.clone(), action, body.to_vec()));
        Ok(())
    }
}

impl Recorder {
    fn take(&self) -> Vec<(String, &'static str, Vec<u8>)> {
        std::mem::take(&mut *self.sent.lock().unwrap())
    }
}

fn plane() -> (Plane, Arc<Scripted>, Arc<Recorder>) {
    let engine = Arc::new(Scripted::default());
    let reporter = Arc::new(Recorder::default());
    let plane = Plane {
        local: "rust-1".to_owned(),
        ledger: Arc::new(Mutex::new(Ledger::default())),
        engine: Arc::clone(&engine) as Arc<dyn Engine>,
        reporter: Arc::clone(&reporter) as Arc<dyn Reporter>,
    };
    (plane, engine, reporter)
}

fn started(body: &[u8]) -> StartedShardEntry {
    let mut input = Input::new(body);
    StartedShardEntry::read(&mut input).unwrap()
}

fn failed(body: &[u8]) -> FailedShardEntry {
    let mut input = Input::new(body);
    FailedShardEntry::read(&mut input).unwrap()
}

#[test]
fn an_assigned_primary_is_opened_and_reported_started_to_the_manager() {
    let (plane, engine, reporter) = plane();
    let state = test_state(20, "rust-1", &[(0, true, state::INITIALIZING, "a0")]);
    let manager = state.nodes.cluster_manager.clone().unwrap();
    plane.apply(&state);
    assert_eq!(*engine.calls.lock().unwrap(), vec!["open 0 true a0"]);
    let sent = reporter.take();
    assert_eq!(sent.len(), 1);
    assert_eq!((sent[0].0.as_str(), sent[0].1), (manager.as_str(), STARTED));
    let entry = started(&sent[0].2);
    assert_eq!(entry.shard.index.name, INDEX);
    assert_eq!(entry.shard.id, 0);
    assert_eq!(entry.allocation_id, "a0");
    assert_eq!(entry.message, "after new shard recovery");
    let terms = &state.metadata.indices.get(INDEX).unwrap().primary_terms;
    assert_eq!(entry.primary_term, *terms.get(&0).unwrap());
    // The same state again owes nothing: the copy is open and reported.
    plane.apply(&state);
    assert!(reporter.take().is_empty());
    assert_eq!(engine.calls.lock().unwrap().len(), 1);
    // Started, the copy is served by the shard actions.
    let held = Held {
        ledger: Arc::clone(&plane.ledger),
        engine: Arc::clone(&plane.engine),
    };
    let shard = entry.shard;
    let copy = held.copy(&shard).unwrap();
    assert_eq!((copy.allocation_id.as_str(), copy.primary), ("a0", true));
    let started_state = test_state(21, "rust-1", &[(0, true, state::STARTED, "a0")]);
    plane.apply(&started_state);
    assert!(reporter.take().is_empty());
}

#[test]
fn a_refused_open_is_reported_failed_once_a_manager_and_forgotten_when_reassigned() {
    let (plane, engine, reporter) = plane();
    *engine.refuse.lock().unwrap() = Some("index record failed".to_owned());
    let state = test_state(20, "rust-1", &[(0, false, state::INITIALIZING, "r0")]);
    plane.apply(&state);
    let sent = reporter.take();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1, FAILURE);
    let entry = failed(&sent[0].2);
    assert_eq!(entry.allocation_id, "r0");
    assert_eq!(entry.message, OPEN_FAILED);
    assert!(entry.mark_as_stale);
    let failure = entry.failure.unwrap();
    assert_eq!(
        failure.exception.message.as_deref(),
        Some("index record failed")
    );
    // Not held: the shard actions refuse it.
    let held = Held {
        ledger: Arc::clone(&plane.ledger),
        engine: Arc::clone(&plane.engine),
    };
    assert!(held.copy(&entry.shard).is_none());
    // The same state again: neither reopened nor reported again.
    plane.apply(&test_state(
        21,
        "rust-1",
        &[(0, false, state::INITIALIZING, "r0")],
    ));
    assert!(reporter.take().is_empty());
    assert_eq!(engine.calls.lock().unwrap().len(), 2, "open then close");
    // A new manager is told again.
    let mut moved = test_state(22, "rust-1", &[(0, false, state::INITIALIZING, "r0")]);
    moved.nodes.cluster_manager = Some("rust-1".to_owned());
    plane.apply(&moved);
    let again = reporter.take();
    assert_eq!((again.len(), again[0].0.as_str()), (1, "rust-1"));
    // Reassigned under a new allocation id, the copy is opened afresh.
    *engine.refuse.lock().unwrap() = None;
    plane.apply(&test_state(
        23,
        "rust-1",
        &[(0, false, state::INITIALIZING, "r1")],
    ));
    assert_eq!(
        engine.calls.lock().unwrap().last().unwrap(),
        "open 0 false r1"
    );
    assert_eq!(reporter.take()[0].1, STARTED);
}

#[test]
fn an_unsent_report_is_sent_with_the_next_state() {
    let (plane, _, reporter) = plane();
    *reporter.down.lock().unwrap() = true;
    let state = test_state(20, "rust-1", &[(0, true, state::INITIALIZING, "a0")]);
    plane.apply(&state);
    assert!(reporter.take().is_empty());
    *reporter.down.lock().unwrap() = false;
    plane.apply(&state);
    let sent = reporter.take();
    assert_eq!((sent.len(), sent[0].1), (1, STARTED));
}

#[test]
fn a_promoted_replica_and_a_moved_copy() {
    let (plane, engine, reporter) = plane();
    plane.apply(&test_state(
        20,
        "rust-1",
        &[(0, false, state::STARTED, "r0")],
    ));
    plane.apply(&test_state(
        21,
        "rust-1",
        &[(0, true, state::STARTED, "r0")],
    ));
    // A copy no longer on this node is closed.
    plane.apply(&test_state(22, "rust-1", &[]));
    let mut gone = test_state(22, "rust-1", &[]);
    let index = gone.routing_table.indices.get(INDEX).unwrap().clone();
    let mut index = index;
    index.shards.insert(
        0,
        IndexShardRoutingTable {
            shard_id: 0,
            shards: vec![routing("java-1", true, state::STARTED, "r0")],
        },
    );
    gone.routing_table.indices.insert(INDEX.to_owned(), index);
    plane.apply(&gone);
    assert_eq!(
        *engine.calls.lock().unwrap(),
        vec!["open 0 false r0", "promote 0 r0", "close 0"]
    );
    // A started copy opened here was never initializing: nothing to report.
    assert!(reporter.take().is_empty());
}

#[test]
fn with_no_manager_nothing_is_reported_until_one_is_elected() {
    let (plane, _, reporter) = plane();
    let mut state = test_state(20, "rust-1", &[(0, true, state::INITIALIZING, "a0")]);
    state.nodes.cluster_manager = None;
    plane.apply(&state);
    assert!(reporter.take().is_empty());
    plane.apply(&test_state(
        21,
        "rust-1",
        &[(0, true, state::INITIALIZING, "a0")],
    ));
    assert_eq!(reporter.take().len(), 1);
}

#[test]
fn no_bucket_fails_every_copy_by_name() {
    let reporter = Arc::new(Recorder::default());
    let plane = Plane {
        local: "rust-1".to_owned(),
        ledger: Arc::new(Mutex::new(Ledger::default())),
        engine: Arc::new(NoBucket),
        reporter: Arc::clone(&reporter) as Arc<dyn Reporter>,
    };
    plane.apply(&test_state(
        20,
        "rust-1",
        &[(0, true, state::INITIALIZING, "a0")],
    ));
    let sent = reporter.take();
    let entry = failed(&sent[0].2);
    assert_eq!(
        entry.failure.unwrap().exception.message.as_deref(),
        Some(NO_BUCKET)
    );
}

#[test]
fn peer_recovery_is_refused_by_name() {
    let mut handlers = oss_transport::server::Handlers::new();
    add_handlers(&mut handlers);
    let handler = handlers.get(super::engine::START_RECOVERY).unwrap();
    let variable = oss_transport::frame::VariableHeader::default();
    let request = oss_transport::server::Request {
        action: super::engine::START_RECOVERY,
        variable: &variable,
        message: &[],
        version: WireVersion::SHELL,
    };
    let mut buf = Vec::new();
    let refused = handler
        .handle(
            &request,
            &mut oss_transport::stream::Output::new(&mut buf, 16),
        )
        .unwrap_err();
    assert!(
        refused
            .message
            .unwrap()
            .contains("peer recovery from a Rust node is refused")
    );
}
