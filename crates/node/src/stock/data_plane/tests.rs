//! Tests of the data plane: each applied state opened, reported and closed
//! through a scripted engine and reporter.

use std::sync::{Arc, Mutex};

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::routing::IndexShardRoutingTable;
use oss_stock_cluster_state::routing::shard::{ShardRouting, state};
use oss_stock_wire::cluster_shard::{FailedShardEntry, StartedShardEntry};
use oss_transport::stream::Input;
use oss_transport::version::WireVersion;

use super::super::committed::Committed;
use super::super::shard_actions::Shards;
use super::engine::{Engine, Held, NO_BUCKET, NoBucket, Prepared};
use super::plan::{DEMOTED, Ledger, MISSING, OPEN_FAILED, RELOCATION, UPDATE_FAILED};
use super::report::{FAILURE, Reporter, STARTED};
use super::support::{INDEX, Recorder, Scripted, routing, test_state};
use super::{DataPlane, Plane, add_handlers};

fn plane() -> (Plane, Arc<Scripted>, Arc<Recorder>) {
    let engine = Arc::new(Scripted::default());
    let reporter = Arc::new(Recorder::default());
    let plane = Plane {
        local: "rust-1".to_owned(),
        ledger: Arc::new(Mutex::new(Ledger::default())),
        settled: Arc::default(),
        engine: Arc::clone(&engine) as Arc<dyn Engine>,
        reporter: Arc::clone(&reporter) as Arc<dyn Reporter>,
        stopping: Arc::default(),
        stop_by: Arc::default(),
    };
    (plane, engine, reporter)
}

fn started(body: &[u8]) -> StartedShardEntry {
    StartedShardEntry::read(&mut Input::new(body)).unwrap()
}

fn failed(body: &[u8]) -> FailedShardEntry {
    FailedShardEntry::read(&mut Input::new(body)).unwrap()
}

fn calls(engine: &Scripted) -> Vec<String> {
    std::mem::take(&mut *engine.calls.lock().unwrap())
}

fn held(plane: &Plane) -> Held {
    Held {
        ledger: Arc::clone(&plane.ledger),
        engine: Arc::clone(&plane.engine),
    }
}

/// `state` with `logs` shard 0's copies replaced by `copies`.
fn with_copies(mut state: ClusterState, copies: Vec<ShardRouting>) -> ClusterState {
    let mut index = Arc::unwrap_or_clone(state.routing_table.indices.get(INDEX).unwrap().clone());
    index.shards.insert(
        0,
        IndexShardRoutingTable {
            shard_id: 0,
            shards: copies,
        },
    );
    state.routing_table.indices.insert(INDEX.to_owned(), index);
    state
}

#[test]
fn a_copy_still_preparing_is_neither_opened_nor_reported_until_it_is_ready_or_failed() {
    let (plane, engine, reporter) = plane();
    let state = test_state(20, "rust-1", &[(0, true, state::INITIALIZING, "a0")]);
    *engine.prepared.lock().unwrap() = Some(Prepared::Pending);
    assert!(!plane.apply(&state), "a pending copy is planned again");
    assert!(calls(&engine).is_empty());
    assert!(reporter.take().is_empty());
    assert!(held(&plane).copy(&plane_shard(&state)).is_none());
    *engine.prepared.lock().unwrap() = None;
    assert!(plane.apply(&state));
    assert_eq!(calls(&engine), vec!["open 0 true a0"]);
    assert_eq!(reporter.take()[0].1, STARTED);
    let (plane, engine, reporter) = super::tests::plane();
    *engine.prepared.lock().unwrap() = Some(Prepared::Failed("no files".to_owned()));
    assert!(plane.apply(&state));
    assert!(calls(&engine).is_empty(), "a failed copy is never opened");
    let sent = reporter.take();
    assert_eq!(sent[0].1, FAILURE);
    let entry = failed(&sent[0].2);
    assert_eq!(entry.message, OPEN_FAILED);
}

fn plane_shard(state: &ClusterState) -> oss_stock_wire::shard::ShardId {
    Ledger::default()
        .plan(state, "rust-1")
        .into_iter()
        .find_map(|s| match s {
            super::plan::Step::Open(a) => Some(a.shard),
            _ => None,
        })
        .unwrap()
}

#[test]
fn an_assigned_primary_is_opened_and_reported_started_with_each_new_state() {
    let (plane, engine, reporter) = plane();
    let state = test_state(20, "rust-1", &[(0, true, state::INITIALIZING, "a0")]);
    let manager = state.nodes.cluster_manager.clone().unwrap();
    assert!(plane.apply(&state));
    assert_eq!(calls(&engine), vec!["open 0 true a0"]);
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
    // The same state again owes nothing.
    assert!(plane.apply(&state));
    assert!(reporter.take().is_empty());
    // A newer state still showing it initializing is told again: the
    // manager answers a started report before acting on it.
    plane.apply(&test_state(
        21,
        "rust-1",
        &[(0, true, state::INITIALIZING, "a0")],
    ));
    assert_eq!(reporter.take().len(), 1);
    assert!(calls(&engine).is_empty());
    // Held, the copy is what the shard actions see.
    let copy = held(&plane).copy(&entry.shard).unwrap();
    assert_eq!((copy.allocation_id.as_str(), copy.primary), ("a0", true));
    // A refresh of it goes to the engine.
    held(&plane).refresh(&entry.shard).unwrap();
    assert_eq!(calls(&engine), vec!["refresh 0"]);
    // Its statistics are the engine's, where the shard actions' own
    // default refuses them as not served.
    let flags = oss_stock_wire::stats::CommonStatsFlags::all();
    held(&plane).stats(&entry.shard, &flags).unwrap();
    assert_eq!(calls(&engine), vec!["stats 0"]);
    // Started, nothing is owed; a term the table raises is taken.
    let mut started_state = test_state(22, "rust-1", &[(0, true, state::STARTED, "a0")]);
    let mut meta = Arc::unwrap_or_clone(started_state.metadata.indices.get(INDEX).unwrap().clone());
    meta.primary_terms.insert(0, 9);
    started_state
        .metadata
        .indices
        .insert(INDEX.to_owned(), meta);
    plane.apply(&started_state);
    assert!(reporter.take().is_empty());
    assert_eq!(held(&plane).copy(&entry.shard).unwrap().primary_term, 9);
}

#[test]
fn a_refused_open_is_failed_with_term_zero_and_resent_until_the_table_drops_it() {
    let (plane, engine, reporter) = plane();
    *engine.refuse.lock().unwrap() = Some("index record failed".to_owned());
    plane.apply(&test_state(
        20,
        "rust-1",
        &[(0, false, state::INITIALIZING, "r0")],
    ));
    assert_eq!(calls(&engine), vec!["open 0 false r0"]);
    let sent = reporter.take();
    assert_eq!((sent.len(), sent[0].1), (1, FAILURE));
    let entry = failed(&sent[0].2);
    assert_eq!(entry.allocation_id, "r0");
    assert_eq!(entry.message, OPEN_FAILED);
    assert_eq!(
        entry.primary_term, 0,
        "a copy failing itself, as localShardFailed"
    );
    assert!(entry.mark_as_stale);
    let failure = entry.failure.unwrap().exception;
    assert_eq!(
        failure.kind,
        Some(oss_transport::exception::ExceptionKind::OpenSearch(68))
    );
    assert_eq!(failure.message.as_deref(), Some("index record failed"));
    assert!(held(&plane).copy(&entry.shard).is_none());
    // The same state: nothing; a newer one still holding it: told again,
    // never reopened.
    plane.apply(&test_state(
        20,
        "rust-1",
        &[(0, false, state::INITIALIZING, "r0")],
    ));
    assert!(reporter.take().is_empty());
    plane.apply(&test_state(
        21,
        "rust-1",
        &[(0, false, state::INITIALIZING, "r0")],
    ));
    let again = reporter.take();
    assert_eq!((again.len(), again[0].1), (1, FAILURE));
    assert!(calls(&engine).is_empty());
    // Reassigned under a new allocation id, it is opened afresh.
    *engine.refuse.lock().unwrap() = None;
    plane.apply(&test_state(
        22,
        "rust-1",
        &[(0, false, state::INITIALIZING, "r1")],
    ));
    assert_eq!(calls(&engine), vec!["open 0 false r1"]);
    assert_eq!(reporter.take()[0].1, STARTED);
}

#[test]
fn an_unsent_report_is_owed_until_sent() {
    let (plane, _, reporter) = plane();
    *reporter.down.lock().unwrap() = true;
    let state = test_state(20, "rust-1", &[(0, true, state::INITIALIZING, "a0")]);
    assert!(!plane.apply(&state));
    *reporter.down.lock().unwrap() = false;
    assert!(plane.apply(&state));
    let sent = reporter.take();
    assert_eq!((sent.len(), sent[0].1), (1, STARTED));
}

#[test]
fn a_replica_is_promoted_a_demoted_primary_failed_and_a_moved_copy_closed() {
    let (plane, engine, reporter) = plane();
    plane.apply(&test_state(
        20,
        "rust-1",
        &[(0, false, state::INITIALIZING, "r0")],
    ));
    plane.apply(&test_state(
        21,
        "rust-1",
        &[(0, false, state::STARTED, "r0")],
    ));
    plane.apply(&test_state(
        22,
        "rust-1",
        &[(0, true, state::STARTED, "r0")],
    ));
    assert_eq!(calls(&engine), vec!["open 0 false r0", "promote 0 r0"]);
    // Moved to another node, the copy is closed and no longer served.
    let state = test_state(23, "rust-1", &[]);
    let moved = with_copies(state, vec![routing("java-1", true, state::STARTED, "r0")]);
    plane.apply(&moved);
    assert_eq!(calls(&engine), vec!["close 0"]);
    assert_eq!(plane.ledger.lock().unwrap().held().count(), 0);
    reporter.take();
    // A held primary the table makes a replica is failed.
    plane.apply(&test_state(
        30,
        "rust-1",
        &[(0, true, state::INITIALIZING, "p0")],
    ));
    plane.apply(&test_state(
        31,
        "rust-1",
        &[(0, false, state::STARTED, "p0")],
    ));
    assert_eq!(calls(&engine), vec!["open 0 true p0", "close 0"]);
    let sent = reporter.take();
    let entry = failed(&sent.last().unwrap().2);
    assert_eq!(entry.message, UPDATE_FAILED);
    assert_eq!(
        entry.failure.unwrap().exception.message.as_deref(),
        Some(DEMOTED)
    );
    // A promotion the engine refuses is failed as an update.
    plane.apply(&test_state(
        40,
        "rust-1",
        &[(0, false, state::INITIALIZING, "q0")],
    ));
    *engine.refuse.lock().unwrap() = Some("head taken".to_owned());
    plane.apply(&test_state(
        41,
        "rust-1",
        &[(0, true, state::STARTED, "q0")],
    ));
    let entry = failed(&reporter.take().last().unwrap().2);
    assert_eq!(
        (entry.allocation_id.as_str(), entry.message.as_str()),
        ("q0", UPDATE_FAILED)
    );
}

#[test]
fn an_active_copy_not_held_is_failed_without_opening_it() {
    let (plane, engine, reporter) = plane();
    plane.apply(&test_state(
        20,
        "rust-1",
        &[(0, true, state::STARTED, "a0")],
    ));
    assert!(calls(&engine).is_empty());
    let entry = failed(&reporter.take()[0].2);
    assert_eq!(
        (entry.allocation_id.as_str(), entry.message.as_str()),
        ("a0", MISSING)
    );
    assert!(entry.failure.is_none());
}

/// A primary on `java-1` relocating to this member as `t0`.
fn relocating_here() -> ShardRouting {
    let mut source = routing("java-1", true, state::RELOCATING, "s0");
    source.relocating_node_id = Some("rust-1".to_owned());
    source.allocation_id.as_mut().unwrap().relocation_id = Some("t0".to_owned());
    source
}

#[test]
fn a_hybrid_relocation_onto_the_member_is_failed_by_name() {
    let (plane, engine, reporter) = plane();
    let mut state = with_copies(test_state(20, "rust-1", &[]), vec![relocating_here()]);
    let mut metadata = Arc::unwrap_or_clone(state.metadata.indices.get(INDEX).unwrap().clone());
    metadata.settings.0.insert(
        "index.routing.allocation.require.oss_storage_hybrid".to_owned(),
        oss_stock_cluster_state::SettingValue::String("true".to_owned()),
    );
    state.metadata.indices.insert(INDEX.to_owned(), metadata);
    plane.apply(&state);
    assert!(calls(&engine).is_empty());
    let entry = failed(&reporter.take()[0].2);
    assert_eq!(entry.allocation_id, "t0");
    assert_eq!(
        entry.failure.unwrap().exception.message.as_deref(),
        Some(RELOCATION)
    );
}

#[test]
fn a_stock_relocation_onto_the_member_opens_its_target() {
    let (plane, engine, _) = plane();
    let state = with_copies(test_state(20, "rust-1", &[]), vec![relocating_here()]);
    plane.apply(&state);
    assert!(calls(&engine).iter().any(|c| c.contains("t0")));
}

#[test]
fn with_no_manager_nothing_is_reported_until_one_is_elected() {
    let (plane, _, reporter) = plane();
    let mut state = test_state(20, "rust-1", &[(0, true, state::INITIALIZING, "a0")]);
    state.nodes.cluster_manager = None;
    assert!(!plane.apply(&state));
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
        stopping: Arc::default(),
        stop_by: Arc::default(),
        settled: Arc::default(),
    };
    plane.apply(&test_state(
        20,
        "rust-1",
        &[(0, true, state::INITIALIZING, "a0")],
    ));
    let entry = failed(&reporter.take()[0].2);
    assert_eq!(
        entry.failure.unwrap().exception.message.as_deref(),
        Some(NO_BUCKET)
    );
}

/// Waits up to 10 s for `done`.
fn eventually(done: impl Fn() -> bool) -> bool {
    let until = std::time::Instant::now()
        .checked_add(std::time::Duration::from_secs(10))
        .unwrap();
    while std::time::Instant::now() < until {
        if done() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    false
}

#[test]
fn the_thread_acts_only_on_its_leaders_states_retries_and_closes_at_stop() {
    let engine = Arc::new(Scripted::default());
    let reporter = Arc::new(Recorder::default());
    let committed = Arc::new(Committed::default());
    let settled = Arc::new(super::Settled::default());
    let told = Arc::new(Mutex::new(Vec::new()));
    let (seen, calls) = (Arc::clone(&told), Arc::clone(&engine));
    settled.subscribe(Arc::new(move |version| {
        let opened = calls.calls.lock().unwrap().len();
        seen.lock().unwrap().push((version, opened));
    }));
    let plane = DataPlane::start(
        "rust-1".to_owned(),
        Arc::clone(&committed),
        (
            Arc::new(Mutex::new(Ledger::default())),
            Arc::clone(&settled),
        ),
        (
            Arc::clone(&engine) as Arc<dyn Engine>,
            Arc::clone(&reporter) as Arc<dyn Reporter>,
        ),
    )
    .unwrap();
    let state = Arc::new(test_state(
        20,
        "rust-1",
        &[(0, true, state::INITIALIZING, "a0")],
    ));
    let manager = state.nodes.cluster_manager.clone().unwrap();
    // Not following, or following another manager: the state waits.
    committed.applied(Arc::clone(&state));
    committed.following(Some("another".to_owned()));
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(engine.calls.lock().unwrap().is_empty());
    assert_eq!(settled.version(), -1, "a state not acted on is not settled");
    // Its manager followed, but unreachable: retried until reached.
    *reporter.down.lock().unwrap() = true;
    committed.following(Some(manager));
    assert!(eventually(|| !engine.calls.lock().unwrap().is_empty()));
    std::thread::sleep(std::time::Duration::from_millis(50));
    *reporter.down.lock().unwrap() = false;
    assert!(eventually(|| !reporter.sent.lock().unwrap().is_empty()));
    assert_eq!(reporter.take()[0].1, STARTED);
    // Settled once its open was done, its report owed or not.
    assert_eq!(settled.version(), 20);
    assert_eq!(told.lock().unwrap().first(), Some(&(20, 1)));
    drop(plane);
    assert_eq!(
        *engine.calls.lock().unwrap(),
        vec!["open 0 true a0", "close 0"]
    );
}

#[test]
fn a_state_whose_steps_a_stop_cut_short_is_not_settled() {
    let (plane, _, _) = plane();
    let state = test_state(20, "rust-1", &[(0, true, state::INITIALIZING, "a0")]);
    plane
        .stopping
        .store(true, std::sync::atomic::Ordering::Release);
    assert!(!plane.apply(&state));
    plane.mark_settled(&state);
    assert_eq!(plane.settled.version(), -1);
    plane
        .stopping
        .store(false, std::sync::atomic::Ordering::Release);
    plane.mark_settled(&state);
    assert_eq!(plane.settled.version(), 20);
}

#[test]
fn peer_recovery_is_refused_by_name() {
    let mut handlers = oss_transport::server::Handlers::new();
    let engine: Arc<dyn Engine> = Arc::new(NoBucket);
    let local = super::gateway::tests::local("rust-1");
    let placement = super::super::placement::Placement::default();
    add_handlers(
        &mut handlers,
        (&local, &placement),
        &Arc::default(),
        &engine,
    );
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

#[path = "failed_tests.rs"]
mod failed_copies;
