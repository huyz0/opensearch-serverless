//! A shard bulk's reroute hop waits for this node's applied state to be as
//! new as the one it was routed with (spec AC-2b).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use oss_stock_wire::bulk::actions::BULK_SHARD;
use oss_stock_wire::bulk::{BulkShardRequest, ReplicationHeader};
use oss_stock_wire::shard::ShardId;
use oss_testkit::stock_fixtures::Kind;
use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::write::{BulkRequest, BulkResponse};
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::server::Handlers;
use oss_transport::stream::Input;

use super::super::data_plane::Settled;
use super::broadcast::{FLUSH_SHARD, REFRESH_SHARD};
use super::broadcast_tests::{live, message, shard_named};
use super::hop::Hop;
use super::stub::Stub;
use super::tests::{call, primary_stub};
use super::{Copy, Member, NoShards, SearchAsk, Searched, Shards, add};

const NODE_CLOSED: Option<ExceptionKind> = Some(ExceptionKind::OpenSearch(9));
const UNAVAILABLE_SHARDS: Option<ExceptionKind> = Some(ExceptionKind::OpenSearch(131));

/// A recorded hop, the version it was routed with, and a primary stub for it.
pub(super) fn recorded() -> (Vec<u8>, i64, Arc<Stub>) {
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

/// A primary that is open only once `open` is set, as a copy the state
/// moves here is open by the time the state is settled.
pub(super) struct Opening {
    pub(super) stub: Arc<Stub>,
    pub(super) open: AtomicBool,
}

impl Shards for Opening {
    fn copy(&self, shard: &ShardId) -> Option<Copy> {
        if self.open.load(Ordering::SeqCst) {
            self.stub.copy(shard)
        } else {
            None
        }
    }

    fn bulk(&self, request: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        self.stub.bulk(request)
    }

    fn get(&self, request: &GetRequest) -> Result<GetResponse, RemoteException> {
        self.stub.get(request)
    }

    fn search(&self, ask: &SearchAsk<'_>) -> Result<Arc<dyn Searched>, RemoteException> {
        self.stub.search(ask)
    }

    fn refresh(&self, shard: &ShardId) -> Result<(), RemoteException> {
        self.stub.refresh(shard)
    }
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
        ..Member::default()
    };
    add(&mut handlers, shards, member);
    handlers
}

#[test]
fn a_hop_to_a_primary_held_is_applied_at_once_whatever_state_it_was_routed_with() {
    let (bytes, routed, stub) = recorded();
    assert!(routed > 0, "the recording names its state");
    let rig = rig(routed - 5);
    let started = Instant::now();
    call(&handlers(stub.clone(), &rig.hop), BULK_SHARD, &bytes).expect("applied");
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(stub.bulks().len(), 1);
}

#[test]
fn a_hop_routed_with_a_newer_state_waits_for_it_then_is_applied() {
    let (bytes, routed, stub) = recorded();
    let rig = rig(routed - 2);
    let opening = Arc::new(Opening {
        stub: Arc::clone(&stub),
        open: AtomicBool::new(false),
    });
    // Taken before the opener starts, so its 200 ms bound the wait.
    let started = Instant::now();
    let settled = Arc::clone(&rig.settled);
    let opened = Arc::clone(&opening);
    let later = thread::spawn(move || {
        thread::sleep(Duration::from_millis(150));
        settled.set(routed - 1);
        thread::sleep(Duration::from_millis(50));
        opened.open.store(true, Ordering::SeqCst);
        settled.set(routed);
    });
    call(&handlers(opening, &rig.hop), BULK_SHARD, &bytes).expect("applied");
    assert!(started.elapsed() >= Duration::from_millis(200), "waited");
    later.join().unwrap();
    assert_eq!(stub.bulks().len(), 1);
}

#[test]
fn a_hop_whose_state_never_comes_is_unavailable_at_its_deadline() {
    let (bytes, routed, _) = recorded();
    let rig = rig(routed - 1);
    let shard = shard_named(&bytes);
    let started = Instant::now();
    let refused = rig
        .hop
        .settled(&shard, routed, started + Duration::from_millis(200))
        .unwrap_err();
    assert!(started.elapsed() >= Duration::from_millis(200));
    assert_eq!(refused.kind, UNAVAILABLE_SHARDS);
    // Java names the shard in front of its words and sets none.
    assert_eq!(refused.shard(), None);
    let words = refused.message.unwrap_or_default();
    assert!(words.contains(&format!("[{routed}]")), "{words}");
    assert!(
        words.starts_with(&format!("[{}][{}] failed", shard.index.name, shard.id)),
        "{words}"
    );
}

#[test]
fn a_stopping_node_ends_the_wait_with_node_closed() {
    let (bytes, routed, _) = recorded();
    let rig = rig(routed - 1);
    let stopping = Arc::clone(&rig.stopping);
    let stop = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        stopping.store(true, Ordering::SeqCst);
    });
    let refused = call(&handlers(Arc::new(NoShards), &rig.hop), BULK_SHARD, &bytes).unwrap_err();
    stop.join().unwrap();
    assert_eq!(refused.kind, NODE_CLOSED);
}

#[test]
fn a_primary_not_held_once_the_state_is_settled_is_retried_by_the_coordinator() {
    let (bytes, routed, _) = recorded();
    let rig = rig(routed);
    let refused = call(&handlers(Arc::new(NoShards), &rig.hop), BULK_SHARD, &bytes).unwrap_err();
    assert_eq!(refused.kind, NODE_CLOSED, "{refused:?}");
}

#[test]
fn a_replica_held_once_the_state_is_settled_is_retried_by_the_coordinator() {
    let (bytes, routed, _) = recorded();
    let shard = shard_named(&bytes);
    let replica = Arc::new(Stub::new(
        &shard.index.name,
        &shard.index.uuid,
        shard.id,
        Copy {
            allocation_id: "r".to_owned(),
            primary: false,
            primary_term: 1,
        },
    ));
    let rig = rig(routed);
    let refused = call(&handlers(replica.clone(), &rig.hop), BULK_SHARD, &bytes).unwrap_err();
    assert_eq!(refused.kind, NODE_CLOSED, "{refused:?}");
    assert!(replica.bulks().is_empty());
}

/// A recorded refresh or flush hop, the version it was routed with, and its
/// shard.
pub(super) fn recorded_broadcast(action: &str) -> (Vec<u8>, i64, ShardId) {
    let set = live();
    let request = set.frames(action, Kind::Request).next().expect("a hop");
    let bytes = message(&set, request);
    let header = ReplicationHeader::read(&mut Input::new(&bytes), false).unwrap();
    let shard = shard_named(&bytes);
    (bytes, header.routed_version, shard)
}

#[test]
fn refresh_and_flush_hops_wait_for_the_routed_state_then_are_answered() {
    for action in [REFRESH_SHARD, FLUSH_SHARD] {
        let (bytes, routed, shard) = recorded_broadcast(action);
        assert!(routed > 0, "{action}: the recording names its state");
        let stub = primary_stub(&shard, "any-allocation", 1);
        let rig = rig(routed - 1);
        let opening = Arc::new(Opening {
            stub: Arc::clone(&stub),
            open: AtomicBool::new(false),
        });
        // Taken before the opener starts, so its 150 ms bound the wait.
        let started = Instant::now();
        let settled = Arc::clone(&rig.settled);
        let opened = Arc::clone(&opening);
        let later = thread::spawn(move || {
            thread::sleep(Duration::from_millis(150));
            opened.open.store(true, Ordering::SeqCst);
            settled.set(routed);
        });
        call(&handlers(opening, &rig.hop), action, &bytes).expect(action);
        assert!(
            started.elapsed() >= Duration::from_millis(150),
            "{action}: waited"
        );
        later.join().unwrap();
        let refreshed = if action == REFRESH_SHARD {
            vec![shard]
        } else {
            Vec::new()
        };
        assert_eq!(stub.refreshes(), refreshed, "{action}");
    }
}

#[test]
fn refresh_and_flush_hops_finding_no_primary_once_settled_are_retried() {
    for action in [REFRESH_SHARD, FLUSH_SHARD] {
        let (bytes, routed, _) = recorded_broadcast(action);
        let rig = rig(routed);
        let refused = call(&handlers(Arc::new(NoShards), &rig.hop), action, &bytes).unwrap_err();
        assert_eq!(refused.kind, NODE_CLOSED, "{action}: {refused:?}");
    }
}
