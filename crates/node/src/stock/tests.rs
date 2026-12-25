//! A member joins a scripted cluster manager over the real transport: it
//! finds the manager through its seed, joins, validates and accepts a
//! published state, applies the commit, and answers follower checks.
//! The manager speaks the wire a Java manager does, with a recorded 3.10.0
//! state; the run against Java nodes is the rig's.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "a test steps small versions and terms"
)]

use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_stock_cluster_state::{ClusterState, CustomRegistry, WireCtx};
use oss_stock_coordination::CoordinationSettings;
use oss_stock_coordination::actions::{
    COMMIT_STATE, FOLLOWER_CHECK, JOIN, LEADER_CHECK, PUBLISH_STATE, REQUEST_PEERS,
    VALIDATE_COMPRESSED_JOIN,
};
use oss_stock_coordination::wire::{
    ApplyCommitRequest, FollowerCheckRequest, JoinRequest, PeersResponse, Publication,
    PublishWithJoinResponse, decode, encode, write_state_payload,
};
use oss_transport::client::{Call, CallError, Client, ClientConfig, PeerId};
use oss_transport::exception::RemoteException;
use oss_transport::node::{DiscoveryNode, TransportAddress};
use oss_transport::server::{Defer, Handler, Handlers, Later, Request, Server, ServerConfig};
use oss_transport::stream::{Output, TaskId};
use oss_transport::version::WireVersion;

use super::{MemberConfig, Running, start};

const WAIT: Duration = Duration::from_secs(30);

#[allow(clippy::disallowed_methods, reason = "a test reads its fixture whole")]
fn recorded(stem: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../stock-cluster-state/tests/fixtures/3.10.0/three-nodes")
        .join(format!("{stem}.bin"));
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn budget() -> MemoryBudget {
    let bytes = 64 << 20;
    MemoryBudget::new(
        &BudgetConfig::new(bytes)
            .with_pool(Pool::Transport, bytes)
            .unwrap(),
    )
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn at(address: SocketAddr) -> TransportAddress {
    TransportAddress {
        ip: address.ip(),
        host: address.ip().to_string(),
        port: i32::from(address.port()),
    }
}

/// The manager's answers that need no script.
struct Answers {
    manager: DiscoveryNode,
    term: i64,
    joins: Mutex<SyncSender<(JoinRequest, Later)>>,
}

impl Handler for Answers {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        match request.action {
            REQUEST_PEERS => PeersResponse {
                cluster_manager: Some(self.manager.clone()),
                known_peers: Vec::new(),
                term: self.term,
            }
            .write(out)
            .map_err(|e| RemoteException::rejected(&e.to_string())),
            LEADER_CHECK => Ok(()),
            other => Err(RemoteException::rejected(&format!(
                "no handler for {other}"
            ))),
        }
    }

    fn handle_or_defer(
        &self,
        request: &Request<'_>,
        out: &mut Output<'_>,
        mut defer: Defer<'_>,
    ) -> Result<(), RemoteException> {
        if request.action != JOIN {
            return self.handle(request, out);
        }
        let join = decode(request.message, "join", JoinRequest::read).unwrap();
        let later = defer.take().expect("room to answer later");
        self.joins.lock().unwrap().send((join, later)).unwrap();
        Ok(())
    }
}

/// A cluster manager in a recorded three-node state, its address made
/// this one's and the other nodes' an unused port.
struct Manager {
    _server: Server,
    client: Client,
    state: ClusterState,
    customs: CustomRegistry,
    joins: Receiver<(JoinRequest, Later)>,
}

impl Manager {
    fn start() -> Self {
        let customs = oss_stock_cluster_state::customs::registry();
        let ctx = WireCtx::new(WireVersion::SHELL, &customs).unwrap();
        let mut state = ClusterState::from_bytes(&recorded("state-20"), &ctx).unwrap();
        let port = free_port();
        let address = SocketAddr::from(([127, 0, 0, 1], port));
        let manager_id = state.nodes.cluster_manager.clone().expect("a manager");
        let ids: Vec<String> = state.nodes.nodes.keys().cloned().collect();
        for id in ids {
            let mut node = state.nodes.nodes.get(&id).unwrap().clone();
            node.address = if id == manager_id {
                at(address)
            } else {
                at(SocketAddr::from(([127, 0, 0, 1], 1)))
            };
            state.nodes.nodes.insert(id, node);
        }
        let manager = state.nodes.nodes.get(&manager_id).unwrap().clone();
        let (send, joins) = sync_channel(4);
        let answers = Arc::new(Answers {
            manager: manager.clone(),
            term: state.metadata.coordination.term,
            joins: Mutex::new(send),
        });
        let mut handlers = Handlers::new();
        for action in [REQUEST_PEERS, JOIN, LEADER_CHECK] {
            handlers.insert(action.to_owned(), Arc::clone(&answers) as Arc<dyn Handler>);
        }
        let config = ServerConfig::new(manager, &state.cluster_name, 8);
        let server = Server::bind(address, config, budget(), handlers).unwrap();
        Self {
            _server: server,
            client: Client::new(ClientConfig::default(), budget()),
            state,
            customs,
            joins,
        }
    }

    fn manager(&self) -> DiscoveryNode {
        let id = self.state.nodes.cluster_manager.as_ref().unwrap();
        self.state.nodes.nodes.get(id).unwrap().clone()
    }

    fn bytes(&self) -> Vec<u8> {
        let ctx = WireCtx::new(WireVersion::SHELL, &self.customs).unwrap();
        let mut buf = Vec::new();
        self.state
            .write(&mut Output::new(&mut buf, 1 << 26), &ctx)
            .unwrap();
        buf
    }

    fn call(
        &self,
        to: &DiscoveryNode,
        action: &'static str,
        body: &[u8],
    ) -> Result<Vec<u8>, CallError> {
        let peer = PeerId {
            address: SocketAddr::new(to.address.ip, u16::try_from(to.address.port).unwrap()),
            ephemeral_id: Some(to.ephemeral_id.clone()),
            zone: None,
        };
        let call = Call {
            action,
            headers: &[],
            compress: false,
            deadline: Instant::now() + WAIT,
        };
        self.client
            .call(&peer, call, |out| out.bytes(body))
            .map(|answer| answer.message().to_vec())
    }

    /// Publishes the state as it is to `node`, then commits it.
    fn publish(&self, node: &DiscoveryNode) -> Result<(), CallError> {
        let publication = Publication::full(&self.bytes());
        let body = encode(1 << 26, |out| {
            write_state_payload(out, &TaskId::EMPTY, publication.payload())
        })
        .unwrap();
        let answer = self.call(node, PUBLISH_STATE, &body)?;
        let accepted = decode(&answer, "publish", PublishWithJoinResponse::read).unwrap();
        assert_eq!(accepted.publish.version, self.state.version);
        assert_eq!(accepted.publish.term, self.state.metadata.coordination.term);
        let commit = ApplyCommitRequest {
            parent: TaskId::EMPTY,
            source: self.manager(),
            term: self.state.metadata.coordination.term,
            version: self.state.version,
        };
        let body = encode(1 << 20, |out| commit.write(out)).unwrap();
        self.call(node, COMMIT_STATE, &body).map(drop)
    }

    /// The next version, `uuid` its state uuid.
    fn next(&mut self, uuid: &str) {
        self.state.version += 1;
        uuid.clone_into(&mut self.state.state_uuid);
    }
}

fn member(manager: &Manager) -> Running {
    let config = MemberConfig {
        cluster: manager.state.cluster_name.clone(),
        name: "rust-member".into(),
        id: "rust-member-id".into(),
        ephemeral: "rust-member-ephemeral".into(),
        bind: SocketAddr::from(([127, 0, 0, 1], free_port())),
        seeds: vec![format!("127.0.0.1:{}", manager.manager().address.port)],
        coordination: CoordinationSettings::default(),
        placement: super::placement::Placement::default(),
        data: None,
    };
    start(&config).unwrap()
}

type Seen = (Option<String>, Option<i64>, Option<String>);

fn wait_for(running: &Running, what: &str, done: impl Fn(&Seen) -> bool) {
    let until = Instant::now() + WAIT;
    loop {
        let view = running.view();
        if done(&view) {
            return;
        }
        assert!(Instant::now() < until, "{what}: still {view:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_member_joins_accepts_the_state_and_follows_the_manager() {
    let mut manager = Manager::start();
    let running = member(&manager);
    let (join, later) = manager.joins.recv_timeout(WAIT).expect("a join");
    let joiner = join.source.clone();
    assert_eq!(joiner.name, "rust-member");
    assert!(
        joiner.roles.is_empty(),
        "no role, so no shard: {:?}",
        joiner.roles
    );
    assert_eq!(joiner.version, WireVersion::SHELL);
    assert_eq!(joiner.address.port, i32::from(running.address().port()));

    // `JoinHelper.sendValidateJoinRequest`: the state as it is.
    let body = encode(1 << 26, |out| {
        write_state_payload(out, &TaskId::EMPTY, &manager.bytes())
    })
    .unwrap();
    manager
        .call(&joiner, VALIDATE_COMPRESSED_JOIN, &body)
        .expect("validated");

    manager
        .state
        .nodes
        .nodes
        .insert(joiner.id.clone(), joiner.clone());
    manager.next("with-the-member");
    manager.publish(&joiner).expect("published and committed");
    later.answer(&[]);
    let (version, uuid) = (manager.state.version, manager.state.state_uuid.clone());
    let leader = manager.manager().name;
    wait_for(&running, "follows and applied", |(l, v, u)| {
        l.as_deref() == Some(leader.as_str()) && *v == Some(version) && u.as_ref() == Some(&uuid)
    });

    let check = FollowerCheckRequest {
        parent: TaskId::EMPTY,
        term: manager.state.metadata.coordination.term,
        sender: manager.manager(),
    };
    let body = encode(1 << 20, |out| check.write(out)).unwrap();
    manager
        .call(&joiner, FOLLOWER_CHECK, &body)
        .expect("checked");

    manager.next("a-later-change");
    manager.publish(&joiner).expect("the next state");
    let (version, uuid) = (manager.state.version, manager.state.state_uuid.clone());
    wait_for(&running, "the next state applied", |(_, v, u)| {
        *v == Some(version) && u.as_ref() == Some(&uuid)
    });
    running.stop();
}

#[test]
fn a_stale_term_check_is_refused_as_a_java_node_refuses_it() {
    let mut manager = Manager::start();
    let running = member(&manager);
    let (join, later) = manager.joins.recv_timeout(WAIT).expect("a join");
    let joiner = join.source.clone();
    manager
        .state
        .nodes
        .nodes
        .insert(joiner.id.clone(), joiner.clone());
    manager.next("with-the-member");
    manager.publish(&joiner).expect("published");
    later.answer(&[]);

    let check = FollowerCheckRequest {
        parent: TaskId::EMPTY,
        term: manager.state.metadata.coordination.term - 1,
        sender: manager.manager(),
    };
    let body = encode(1 << 20, |out| check.write(out)).unwrap();
    let Err(CallError::Remote(refused)) = manager.call(&joiner, FOLLOWER_CHECK, &body) else {
        panic!("a stale check is refused");
    };
    assert_eq!(
        refused.root().kind,
        Some(oss_transport::exception::ExceptionKind::OpenSearch(150)),
        "CoordinationStateRejectedException: {refused:?}"
    );
    running.stop();
}

#[test]
fn a_tls_client_is_dropped_never_left_waiting() {
    use std::io::{Read, Write};
    let manager = Manager::start();
    let running = member(&manager);
    let mut tls = std::net::TcpStream::connect(running.address()).unwrap();
    tls.set_read_timeout(Some(WAIT)).unwrap();
    // A TLS 1.2 client hello's record header and the start of its body.
    tls.write_all(&[0x16, 0x03, 0x01, 0x00, 0x40, 0x01, 0x00, 0x00, 0x3c])
        .unwrap();
    let started = Instant::now();
    let mut buf = [0u8; 64];
    let read = tls.read(&mut buf);
    assert!(
        matches!(read, Ok(0) | Err(_)),
        "closed, not answered: {read:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(5), "closed at once");
    running.stop();
}

/// A row of the nodes-level recordings, as bytes.
fn nodes_fixture(kind: &str, desc: &str) -> Vec<u8> {
    let line = include_str!("../../../stock-wire/tests/fixtures/nodes.txt")
        .lines()
        .find(|l| l.starts_with(&format!("{kind}\t{desc}\t")))
        .unwrap();
    let hex = line.rsplit('\t').next().unwrap();
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn a_member_answers_each_nodes_action_over_the_transport() {
    use oss_stock_wire::nodes::actions::{HOT_THREADS, INFO, STATS, USAGE};
    let manager = Manager::start();
    let running = member(&manager);
    let (join, _later) = manager.joins.recv_timeout(WAIT).expect("a join");
    let me = join.source.clone();
    // Each answer starts with the member itself, with its attributes; what
    // follows tells the actions apart.
    let answered = |action, kind: &str, desc: &str| -> Vec<u8> {
        let answer = manager
            .call(&me, action, &nodes_fixture(kind, desc))
            .unwrap_or_else(|e| panic!("{action}: {e:?}"));
        let mut input = oss_transport::stream::Input::new(&answer);
        let node = DiscoveryNode::read(&mut input).unwrap();
        assert_eq!(node.ephemeral_id, me.ephemeral_id, "{action}");
        input.rest().to_vec()
    };
    // Info: the version, then the build naming the stock version.
    let info = answered(INFO, "info_request", "all");
    assert!(info.windows(6).any(|w| w == b"3.10.0"), "info names 3.10.0");
    // Stats: a timestamp, then the indices section present.
    let stats = answered(STATS, "stats_request", "cat_nodes");
    assert!(stats.len() > 400, "stats carry every asked section");
    // Usage: two longs, then the two maps as type 10, both empty.
    let usage = answered(USAGE, "usage_request", "all");
    assert_eq!(usage.get(16..), Some(&[10u8, 0, 10, 0][..]));
    // Hot threads: one string saying the threads are not sampled.
    let hot = answered(HOT_THREADS, "hot_threads_request", "default");
    assert!(hot.windows(11).any(|w| w == b"not sampled"));
    let Err(CallError::Remote(refused)) =
        manager.call(&me, INFO, &nodes_fixture("info_request", "ingest"))
    else {
        panic!("ingest info asked alone is refused");
    };
    assert!(
        refused
            .root()
            .message
            .as_deref()
            .unwrap_or("")
            .contains("ingest"),
        "{refused:?}"
    );
    running.stop();
}

#[test]
fn a_member_serving_a_mode_enrols_its_lease_and_renews_only_once_held() {
    let manager = Manager::start();
    let root = std::env::temp_dir().join(format!("stock-member-{}", free_port()));
    std::fs::create_dir_all(&root).unwrap();
    let data = crate::boot::NodeConfig::from_lookup(|key| match key {
        "OSS_STORE" => Some("fs".into()),
        "OSS_FS_ROOT" => Some(root.display().to_string()),
        "OSS_NODE_ID" => Some("rust-member-id".into()),
        _ => None,
    })
    .unwrap();
    let config = MemberConfig {
        cluster: manager.state.cluster_name.clone(),
        name: "rust-member".into(),
        id: "rust-member-id".into(),
        ephemeral: "rust-member-ephemeral".into(),
        bind: SocketAddr::from(([127, 0, 0, 1], free_port())),
        seeds: vec![format!("127.0.0.1:{}", manager.manager().address.port)],
        coordination: CoordinationSettings::default(),
        placement: super::placement::Placement::parse("hybrid", "").unwrap(),
        data: Some(std::sync::Arc::new(data)),
    };
    let running = start(&config).unwrap();
    let key = oss_format::lease_key("", "rust-member-id").unwrap();
    let stored = std::fs::read_dir(&root)
        .unwrap()
        .filter_map(Result::ok)
        .count();
    assert!(stored > 0, "the lease is in the store: {key}");
    let lease = || {
        let store =
            crate::boot::support::store_of(&crate::boot::StoreChoice::Fs { root: root.clone() })
                .unwrap();
        let state = crate::meta_registers::MetaRegisters::default().lease_state(&store);
        let mut buf = vec![0u8; 1 << 16];
        let read = state.read(&key, &mut buf).unwrap().unwrap();
        let lease = oss_format::NodeLease::parse(&buf[..read.len]).unwrap();
        (lease.ephemeral_id, lease.address, read.generation)
    };
    let (ephemeral, address, generation) = lease();
    assert_eq!(ephemeral, "rust-member-ephemeral");
    assert_eq!(address, running.address().to_string());
    // Not yet held by any manager's state: nothing more is written.
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(lease().2, generation);
    running.stop();
    std::fs::remove_dir_all(&root).ok();
}
