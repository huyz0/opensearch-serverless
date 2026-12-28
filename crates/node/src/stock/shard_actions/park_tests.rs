//! Hops that would wait for a settled state are parked and hold no thread
//! (spec AC-2d), over a real transport server.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "a test steps state versions and deadlines"
)]

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_stock_wire::bulk::BulkShardRequest;
use oss_stock_wire::bulk::actions::BULK_SHARD;
use oss_stock_wire::common::TimeValue;
use oss_transport::client::{Call, CallError, Client, ClientConfig, PeerId};
use oss_transport::exception::ExceptionKind;
use oss_transport::node::{DiscoveryNode, TransportAddress};
use oss_transport::server::{Handlers, Server, ServerConfig};
use oss_transport::stream::Input;
use oss_transport::version::WireVersion;

use super::super::data_plane::Settled;
use super::broadcast::REFRESH_SHARD;
use super::hop::{self, Hop};
use super::hop_tests::{Opening, recorded, recorded_broadcast};
use super::lanes::{broadcast_lane, write_lane};
use super::park::Bounds;
use super::tests::{encode, primary_stub};
use super::{Member, Shards, add};

const NODE_CLOSED: Option<ExceptionKind> = Some(ExceptionKind::OpenSearch(9));
const UNAVAILABLE_SHARDS: Option<ExceptionKind> = Some(ExceptionKind::OpenSearch(131));
const WAIT: Duration = Duration::from_secs(10);

fn budget() -> MemoryBudget {
    let bytes = 64 << 20;
    MemoryBudget::new(
        &BudgetConfig::new(bytes)
            .with_pool(Pool::Transport, bytes)
            .unwrap(),
    )
}

fn node() -> DiscoveryNode {
    DiscoveryNode {
        name: "member".into(),
        id: "member".into(),
        ephemeral_id: "eph".into(),
        host_name: "127.0.0.1".into(),
        host_address: "127.0.0.1".into(),
        address: TransportAddress {
            ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            host: "127.0.0.1".into(),
            port: 9300,
        },
        stream_address: None,
        attributes: Vec::new(),
        roles: Vec::new(),
        version: WireVersion::SHELL,
    }
}

/// A member's shard actions on a server whose write lane has `workers`
/// threads, over a primary that opens once the test says, and a hop
/// parking at most `bounds`.
struct Rig {
    server: Server,
    client: Arc<Client>,
    settled: Arc<Settled>,
    stopping: Arc<AtomicBool>,
    hop: Arc<Hop>,
    opening: Arc<Opening>,
}

fn rig(version: i64, workers: usize, bounds: Bounds, opening: Arc<Opening>) -> Rig {
    let settled = Arc::new(Settled::default());
    settled.set(version);
    let stopping = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stopping);
    let hop = Arc::new(Hop::bounded(
        &settled,
        Arc::new(move || flag.load(Ordering::SeqCst)),
        bounds,
    ));
    let mut handlers = Handlers::new();
    let member = Member {
        grow: None,
        hop: Some(Arc::clone(&hop)),
        ..Member::default()
    };
    add(
        &mut handlers,
        Arc::clone(&opening) as Arc<dyn Shards>,
        member,
    );
    let mut config = ServerConfig::new(node(), "cluster", 4);
    config.workers = 1;
    config.queue = 8;
    config.lanes = vec![write_lane(workers, 8), broadcast_lane(8)];
    let server = Server::bind("127.0.0.1:0".parse().unwrap(), config, budget(), handlers).unwrap();
    Rig {
        server,
        client: Arc::new(Client::new(ClientConfig::default(), budget())),
        settled,
        stopping,
        hop,
        opening,
    }
}

fn closed_primary() -> (Vec<u8>, i64, Arc<Opening>) {
    let (bytes, routed, stub) = recorded();
    let opening = Arc::new(Opening {
        stub,
        open: AtomicBool::new(false),
    });
    (bytes, routed, opening)
}

impl Rig {
    fn spawn(
        &self,
        action: &'static str,
        body: &[u8],
    ) -> thread::JoinHandle<Result<Vec<u8>, CallError>> {
        let client = Arc::clone(&self.client);
        let peer = PeerId {
            address: self.server.address(),
            ephemeral_id: Some("eph".into()),
            zone: None,
        };
        let body = body.to_vec();
        thread::spawn(move || {
            let call = Call {
                action,
                headers: &[],
                compress: false,
                deadline: Instant::now() + Duration::from_secs(90),
            };
            client
                .call(&peer, call, |out| out.bytes(&body))
                .map(|answer| answer.message().to_vec())
        })
    }

    /// Waits until `count` hops are parked.
    fn parked(&self, count: usize) {
        let end = Instant::now() + WAIT;
        while self.hop.parked() != count {
            assert!(
                Instant::now() < end,
                "{} parked, not {count}",
                self.hop.parked()
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn open_and_settle(&self, routed: i64) {
        self.opening.open.store(true, Ordering::SeqCst);
        self.settled.set(routed);
    }
}

fn refused(answer: Result<Vec<u8>, CallError>) -> oss_transport::exception::RemoteException {
    match answer {
        Err(CallError::Remote(e)) => e.root().clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn waiting_hops_hold_no_lane_thread_and_are_answered_once_the_state_settles() {
    let (bytes, routed, opening) = closed_primary();
    let rig = rig(routed - 1, 1, Bounds::default(), opening);
    let calls: Vec<_> = (0..3).map(|_| rig.spawn(BULK_SHARD, &bytes)).collect();
    // One lane thread: had any hop waited on it, the others could not
    // have reached the handler.
    rig.parked(3);
    rig.open_and_settle(routed);
    for call in calls {
        call.join().unwrap().expect("applied once settled");
    }
    assert_eq!(rig.opening.stub.bulks().len(), 3);
    rig.parked(0);
    // The parking thread ended with nothing held; the next hop that waits
    // starts it again.
    rig.opening.open.store(false, Ordering::SeqCst);
    let next = rig.spawn(BULK_SHARD, &bytes_routed(&bytes, routed + 1));
    rig.parked(1);
    rig.open_and_settle(routed + 1);
    next.join().unwrap().expect("parked again, then applied");
    rig.parked(0);
}

/// `bytes`, a recorded hop, routed with `routed`.
fn bytes_routed(bytes: &[u8], routed: i64) -> Vec<u8> {
    let mut bulk = BulkShardRequest::read(&mut Input::new(bytes)).unwrap();
    bulk.header.routed_version = routed;
    encode(|out| bulk.write(out))
}

#[test]
fn a_parked_refresh_is_answered_once_the_state_settles() {
    let (bytes, routed, shard) = recorded_broadcast(REFRESH_SHARD);
    let opening = Arc::new(Opening {
        stub: primary_stub(&shard, "any-allocation", 1),
        open: AtomicBool::new(false),
    });
    let rig = rig(routed - 1, 1, Bounds::default(), opening);
    let call = rig.spawn(REFRESH_SHARD, &bytes);
    rig.parked(1);
    rig.open_and_settle(routed);
    call.join().unwrap().expect("refreshed once settled");
    assert_eq!(rig.opening.stub.refreshes(), vec![shard]);
}

#[test]
fn a_parked_hop_past_its_deadline_is_unavailable() {
    let (bytes, routed, opening) = closed_primary();
    let mut bulk = BulkShardRequest::read(&mut Input::new(&bytes)).unwrap();
    bulk.header.timeout = TimeValue {
        duration: 300,
        unit: 2,
    };
    let bytes = encode(|out| bulk.write(out));
    let rig = rig(routed - 1, 1, Bounds::default(), opening);
    let started = Instant::now();
    let call = rig.spawn(BULK_SHARD, &bytes);
    rig.parked(1);
    let e = refused(call.join().unwrap());
    assert_eq!(e.kind, UNAVAILABLE_SHARDS, "{e:?}");
    assert!(started.elapsed() >= Duration::from_millis(300));
    assert!(started.elapsed() < Duration::from_secs(5));
    let words = e.message.unwrap_or_default();
    assert!(
        words.contains(&format!("expected at least [{routed}]")),
        "{words}"
    );
    rig.parked(0);
}

#[test]
fn a_stop_ends_a_parked_hop_with_node_closed() {
    let (bytes, routed, opening) = closed_primary();
    let rig = rig(routed - 1, 1, Bounds::default(), opening);
    let call = rig.spawn(BULK_SHARD, &bytes);
    rig.parked(1);
    let stopped = Instant::now();
    rig.stopping.store(true, Ordering::SeqCst);
    let e = refused(call.join().unwrap());
    assert_eq!(e.kind, NODE_CLOSED, "{e:?}");
    assert!(stopped.elapsed() < Duration::from_secs(2));
}

#[test]
fn a_parked_hop_finding_no_primary_once_settled_is_retried() {
    let (bytes, routed, opening) = closed_primary();
    let rig = rig(routed - 1, 1, Bounds::default(), opening);
    let call = rig.spawn(BULK_SHARD, &bytes);
    rig.parked(1);
    rig.settled.set(routed);
    let e = refused(call.join().unwrap());
    assert_eq!(e.kind, NODE_CLOSED, "{e:?}");
    assert!(rig.opening.stub.bulks().is_empty());
}

#[test]
fn past_its_bound_a_hop_waits_on_its_lane_thread() {
    let (bytes, routed, opening) = closed_primary();
    let bounds = Bounds {
        count: 1,
        bytes: 1 << 20,
    };
    let rig = rig(routed - 1, 2, bounds, opening);
    let first = rig.spawn(BULK_SHARD, &bytes);
    rig.parked(1);
    let second = rig.spawn(BULK_SHARD, &bytes);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(rig.hop.parked(), 1, "the second waits on its thread");
    assert!(!second.is_finished());
    rig.open_and_settle(routed);
    first.join().unwrap().expect("parked, then applied");
    second.join().unwrap().expect("waited, then applied");
    assert_eq!(rig.opening.stub.bulks().len(), 2);
    // A message past the byte bound is not parked either.
    let (bytes, routed, opening) = closed_primary();
    let tight = Bounds {
        count: 8,
        bytes: bytes.len() - 1,
    };
    let rig = rig_waiting(routed, tight, opening);
    let call = rig.spawn(BULK_SHARD, &bytes);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(rig.hop.parked(), 0);
    rig.open_and_settle(routed);
    call.join().unwrap().expect("waited, then applied");
}

fn rig_waiting(routed: i64, bounds: Bounds, opening: Arc<Opening>) -> Rig {
    rig(routed - 1, 1, bounds, opening)
}

#[test]
fn a_resumed_hop_keeps_the_deadline_it_parked_with() {
    let minute = TimeValue {
        duration: 1,
        unit: 4,
    };
    let soon = Instant::now() + Duration::from_millis(50);
    assert_eq!(hop::resumed(soon, || hop::deadline(&minute)), soon);
    assert!(hop::deadline(&minute) > Instant::now() + Duration::from_secs(50));
}
