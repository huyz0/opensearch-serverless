//! The write lane over a real transport server: a shard bulk waiting on
//! its lane thread holds no shared worker, answers and failures reach the
//! caller, and a full lane rejects as a full Java `write` queue does.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_transport::client::{Call, CallError, Client, ClientConfig, PeerId};
use oss_transport::exception::RemoteException;
use oss_transport::node::{DiscoveryNode, TransportAddress};
use oss_transport::server::{Handler, Handlers, Request, Server, ServerConfig};
use oss_transport::stream::Output;
use oss_transport::version::WireVersion;

use super::broadcast::{FLUSH_SHARD, REFRESH_SHARD};
use super::{BULK_SHARD, BULK_SHARD_PRIMARY, BULK_SHARD_REPLICA, write_lane};

const WAIT: Duration = Duration::from_secs(30);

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

/// Answers once the test lets it, saying it started first.
struct Gate {
    started: SyncSender<()>,
    go: Mutex<Receiver<Result<(), String>>>,
}

impl Handler for Gate {
    fn handle(&self, _: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        self.started.send(()).unwrap();
        let next = self.go.lock().unwrap().recv().unwrap();
        match next {
            Ok(()) => out
                .string("written")
                .map_err(|_| RemoteException::status("too big", "INTERNAL_SERVER_ERROR")),
            Err(message) => Err(RemoteException::status(&message, "BAD_REQUEST")),
        }
    }
}

/// Answers at once.
struct Now;

impl Handler for Now {
    fn handle(&self, _: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        out.bool(true)
            .map_err(|_| RemoteException::status("too big", "INTERNAL_SERVER_ERROR"))
    }
}

struct Rig {
    server: Server,
    client: Arc<Client>,
    started: Receiver<()>,
    go: SyncSender<Result<(), String>>,
}

/// A server of one shared worker, the shard bulks on a write lane of
/// `workers` threads and `queue` waiting.
fn rig(workers: usize, queue: usize) -> Rig {
    let (started, started_rx) = sync_channel(64);
    let (go, go_rx) = sync_channel(64);
    let gate: Arc<dyn Handler> = Arc::new(Gate {
        started,
        go: Mutex::new(go_rx),
    });
    let mut handlers = Handlers::new();
    handlers.insert(BULK_SHARD.to_owned(), Arc::clone(&gate));
    handlers.insert(BULK_SHARD_PRIMARY.to_owned(), gate);
    handlers.insert("test:now".to_owned(), Arc::new(Now));
    let mut config = ServerConfig::new(node(), "cluster", 4);
    config.workers = 1;
    config.queue = 4;
    config.lanes = vec![write_lane(workers, queue)];
    let server = Server::bind("127.0.0.1:0".parse().unwrap(), config, budget(), handlers).unwrap();
    Rig {
        server,
        client: Arc::new(Client::new(ClientConfig::default(), budget())),
        started: started_rx,
        go,
    }
}

impl Rig {
    fn peer(&self) -> PeerId {
        PeerId {
            address: self.server.address(),
            ephemeral_id: Some("eph".into()),
            zone: None,
        }
    }

    fn send(&self, action: &'static str, body: &[u8]) -> Result<Vec<u8>, CallError> {
        let call = Call {
            action,
            headers: &[],
            compress: false,
            deadline: later(),
        };
        self.client
            .call(&self.peer(), call, |out| out.bytes(body))
            .map(|answer| answer.message().to_vec())
    }

    fn spawn(
        &self,
        action: &'static str,
        body: usize,
    ) -> thread::JoinHandle<Result<Vec<u8>, CallError>> {
        let client = Arc::clone(&self.client);
        let peer = self.peer();
        thread::spawn(move || {
            let call = Call {
                action,
                headers: &[],
                compress: false,
                deadline: later(),
            };
            client
                .call(&peer, call, |out| out.bytes(&vec![7; body]))
                .map(|answer| answer.message().to_vec())
        })
    }
}

fn status(result: Result<Vec<u8>, CallError>) -> u16 {
    match result {
        Err(CallError::Remote(e)) => e.http_status(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_waiting_write_holds_no_shared_worker_and_its_answer_reaches_the_caller() {
    let rig = rig(2, 8);
    let first = rig.spawn(BULK_SHARD, 16);
    let second = rig.spawn(BULK_SHARD_PRIMARY, 16);
    rig.started.recv_timeout(WAIT).unwrap();
    rig.started.recv_timeout(WAIT).unwrap();
    // Both writes wait on lane threads; the one shared worker still answers.
    for _ in 0..3 {
        assert_eq!(rig.send("test:now", b"").unwrap(), [1]);
    }
    rig.go.send(Ok(())).unwrap();
    rig.go.send(Err("the write is refused".to_owned())).unwrap();
    let answers = [first.join().unwrap(), second.join().unwrap()];
    let written = answers.iter().filter(|a| a.is_ok()).count();
    assert_eq!(written, 1, "{answers:?}");
    let ok = answers.iter().find_map(|a| a.as_ref().ok()).unwrap();
    assert_eq!(ok.as_slice(), b"\x07written");
    let failed = answers.into_iter().find(Result::is_err).unwrap();
    match failed {
        Err(CallError::Remote(e)) => {
            assert_eq!(e.http_status(), 400);
            assert_eq!(e.root().message.as_deref(), Some("the write is refused"));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn writes_past_the_lane_queue_are_rejected_as_a_full_write_queue() {
    // One thread, one write waiting: of two more sent at once, whichever
    // reaches the queue second is rejected.
    let rig = rig(1, 1);
    let running = rig.spawn(BULK_SHARD_PRIMARY, 16);
    rig.started.recv_timeout(WAIT).unwrap();
    let racing = [rig.spawn(BULK_SHARD, 16), rig.spawn(BULK_SHARD_PRIMARY, 16)];
    let deadline = later();
    while !racing.iter().any(thread::JoinHandle::is_finished) {
        assert!(Instant::now() < deadline, "neither write was rejected");
        thread::sleep(Duration::from_millis(5));
    }
    // The shared worker is not the lane's overflow.
    assert_eq!(rig.send("test:now", b"").unwrap(), [1]);
    rig.go.send(Ok(())).unwrap();
    rig.started.recv_timeout(WAIT).unwrap();
    rig.go.send(Ok(())).unwrap();
    running.join().unwrap().unwrap();
    let mut rejected = 0;
    for write in racing {
        match write.join().unwrap() {
            Ok(_) => {}
            other => {
                assert_eq!(status(other), 429);
                rejected += 1;
            }
        }
    }
    assert_eq!(rejected, 1);
}

#[test]
fn the_lane_holds_enough_writes_waiting_on_the_log_to_fill_a_window() {
    // A write here waits for its log window (100 ms by default) on its lane
    // thread; one thread a core, as Java sizes `write` for a translog fsync,
    // lets only that many shard bulks of the whole member share a window.
    let lanes = super::lanes(true);
    let Some(lane) = lanes
        .iter()
        .find(|lane| lane.actions.iter().any(|a| a == BULK_SHARD))
    else {
        panic!("{lanes:?}")
    };
    assert_eq!(lane.workers, super::WRITE_WORKERS);
    const { assert!(super::WRITE_WORKERS >= 64) };
    const { assert!(super::WRITE_QUEUE >= super::WRITE_WORKERS) };
}

#[test]
fn every_hop_that_may_wait_runs_on_a_lane_and_refreshes_apart_from_the_bulks() {
    // A hop that waits for the routed state on a shared worker could hold
    // back that state; a refresh or flush on the write lane would be
    // rejected when bulks fill it.
    let lanes = super::lanes(true);
    let lane_of = |action: &str| {
        lanes
            .iter()
            .position(|lane| lane.actions.iter().any(|a| a == action))
            .unwrap_or_else(|| panic!("{action} on no lane: {lanes:?}"))
    };
    let writes = lane_of(BULK_SHARD);
    assert_eq!(lane_of(BULK_SHARD_PRIMARY), writes);
    let broadcasts = lane_of(REFRESH_SHARD);
    assert_eq!(lane_of(FLUSH_SHARD), broadcasts);
    assert_ne!(broadcasts, writes);
    // A stock replica's phases hold its copy for an fsync or a commit, and
    // a rejected one fails the copy: apart from the shared workers and from
    // the primary hops.
    let replicas = lane_of(BULK_SHARD_REPLICA);
    assert_eq!(lane_of(super::broadcast::REFRESH_REPLICA), replicas);
    assert_eq!(lane_of(super::broadcast::FLUSH_REPLICA), replicas);
    assert_ne!(replicas, writes);
    assert_ne!(replicas, broadcasts);
    // A stock primary's recovery source holds its thread for the whole
    // copy: apart from every other lane, and only where stock shards are.
    let sources = lane_of(oss_stock_wire::recovery::actions::START_RECOVERY);
    assert!(![writes, broadcasts, replicas].contains(&sources));
    let plain = super::lanes(false);
    assert_eq!(plain.len(), lanes.len() - 1);
    assert!(plain.iter().all(|lane| {
        lane.actions
            .iter()
            .all(|a| a != oss_stock_wire::recovery::actions::START_RECOVERY)
    }));
}

/// The time a call or a wait may take from now.
fn later() -> Instant {
    Instant::now().checked_add(WAIT).unwrap()
}
