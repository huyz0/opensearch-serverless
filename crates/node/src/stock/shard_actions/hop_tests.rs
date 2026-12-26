//! A shard bulk's reroute hop waits for this node's applied state to be as
//! new as the one it was routed with (spec AC-2b).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use oss_stock_wire::bulk::BulkShardRequest;
use oss_stock_wire::bulk::actions::BULK_SHARD;
use oss_testkit::stock_fixtures::Kind;
use oss_transport::exception::ExceptionKind;
use oss_transport::server::Handlers;
use oss_transport::stream::Input;

use super::super::data_plane::Settled;
use super::broadcast_tests::{live, message, shard_named};
use super::hop::Hop;
use super::stub::Stub;
use super::tests::{call, primary_stub};
use super::{Member, NoShards, Shards, add};

const NODE_CLOSED: Option<ExceptionKind> = Some(ExceptionKind::OpenSearch(9));
const UNAVAILABLE_SHARDS: Option<ExceptionKind> = Some(ExceptionKind::OpenSearch(131));

/// A recorded hop, the version it was routed with, and a primary stub for it.
fn recorded() -> (Vec<u8>, i64, Arc<Stub>) {
    let set = live();
    let request = set.frames(BULK_SHARD, Kind::Request).next().expect("a hop");
    let bytes = message(&set, request);
    let routed = BulkShardRequest::read(&mut Input::new(&bytes))
        .unwrap()
        .header
        .routed_version;
    let shard = shard_named(&bytes);
    (bytes, routed, primary_stub(&shard, "any-allocation", 1))
}

struct Rig {
    settled: Arc<Settled>,
    stopping: Arc<AtomicBool>,
    hop: Arc<Hop>,
}

fn rig(version: i64) -> Rig {
    let settled = Arc::new(Settled::default());
    settled.set(version);
    let stopping = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stopping);
    let hop = Arc::new(Hop::new(
        &settled,
        Arc::new(move || flag.load(Ordering::SeqCst)),
    ));
    Rig {
        settled,
        stopping,
        hop,
    }
}

fn handlers(shards: Arc<dyn Shards>, hop: &Arc<Hop>) -> Handlers {
    let mut handlers = Handlers::new();
    let member = Member {
        grow: None,
        hop: Some(Arc::clone(hop)),
    };
    add(&mut handlers, shards, member);
    handlers
}

#[test]
fn a_hop_routed_with_a_state_this_node_settled_is_applied_at_once() {
    let (bytes, routed, stub) = recorded();
    assert!(routed > 0, "the recording names its state");
    let rig = rig(routed);
    let started = Instant::now();
    call(&handlers(stub.clone(), &rig.hop), BULK_SHARD, &bytes).expect("applied");
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(stub.bulks().len(), 1);
}

#[test]
fn a_hop_routed_with_a_newer_state_waits_for_it_then_is_applied() {
    let (bytes, routed, stub) = recorded();
    let rig = rig(routed - 1);
    let settled = Arc::clone(&rig.settled);
    let later = thread::spawn(move || {
        thread::sleep(Duration::from_millis(150));
        settled.set(routed - 1);
        thread::sleep(Duration::from_millis(50));
        settled.set(routed);
    });
    let started = Instant::now();
    call(&handlers(stub.clone(), &rig.hop), BULK_SHARD, &bytes).expect("applied");
    assert!(started.elapsed() >= Duration::from_millis(200), "waited");
    later.join().unwrap();
    assert_eq!(stub.bulks().len(), 1);
}

#[test]
fn a_hop_whose_state_never_comes_is_unavailable_at_its_deadline() {
    let (_, routed, _) = recorded();
    let rig = rig(routed - 1);
    let (bytes, ..) = recorded();
    let shard = shard_named(&bytes);
    let started = Instant::now();
    let refused = rig
        .hop
        .settled(&shard, routed, started + Duration::from_millis(200))
        .unwrap_err();
    assert!(started.elapsed() >= Duration::from_millis(200));
    assert_eq!(refused.kind, UNAVAILABLE_SHARDS);
    let words = refused.message.unwrap_or_default();
    assert!(words.contains(&format!("[{routed}]")), "{words}");
}

#[test]
fn a_stopping_node_ends_the_wait_with_node_closed() {
    let (bytes, routed, stub) = recorded();
    let rig = rig(routed - 1);
    let stopping = Arc::clone(&rig.stopping);
    let stop = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        stopping.store(true, Ordering::SeqCst);
    });
    let refused = call(&handlers(stub.clone(), &rig.hop), BULK_SHARD, &bytes).unwrap_err();
    stop.join().unwrap();
    assert_eq!(refused.kind, NODE_CLOSED);
    assert!(stub.bulks().is_empty());
}

#[test]
fn a_primary_not_held_once_the_state_is_settled_is_retried_by_the_coordinator() {
    let (bytes, routed, _) = recorded();
    let rig = rig(routed);
    let refused = call(&handlers(Arc::new(NoShards), &rig.hop), BULK_SHARD, &bytes).unwrap_err();
    assert_eq!(refused.kind, NODE_CLOSED, "{refused:?}");
}
