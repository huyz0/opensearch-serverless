//! The member's calls to its peers over its transport client: a replica
//! phase or report, and a recovery's start, against a real server.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_stock_wire::recovery::actions::START_RECOVERY;
use oss_stock_wire::recovery::{RecoveryResponse, StartRecoveryRequest};
use oss_stock_wire::shard::{Index, ShardId};
use oss_transport::client::{CallError, Client, ClientConfig};
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::node::{DiscoveryNode, TransportAddress};
use oss_transport::server::{Handler, Handlers, Request, Server, ServerConfig};
use oss_transport::stream::{Output, TaskId};
use oss_transport::version::WireVersion;

use super::super::data_plane::{OverTransport as Reports, Reporter};
use super::super::shard_actions::cluster_growth::OverTransport as Puts;
use super::super::shard_actions::mapping_put::{AUTO_PUT, Put};
use super::peers::{NoPeers, OverClient as Peers, PeerCall};
use super::recovery::{OverClient as Starts, StartCall};

const ECHO: &str = "internal:test/echo";
const REPORTED: &str = "internal:cluster/shard/started";

fn budget() -> MemoryBudget {
    let bytes = 64 << 20;
    MemoryBudget::new(
        &BudgetConfig::new(bytes)
            .with_pool(Pool::Transport, bytes)
            .unwrap(),
    )
}

fn node(port: i32) -> DiscoveryNode {
    DiscoveryNode {
        name: "peer".into(),
        id: "peer".into(),
        ephemeral_id: "peer-eph".into(),
        host_name: "127.0.0.1".into(),
        host_address: "127.0.0.1".into(),
        address: TransportAddress {
            ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            host: "127.0.0.1".into(),
            port,
        },
        stream_address: None,
        attributes: Vec::new(),
        roles: Vec::new(),
        version: WireVersion::SHELL,
    }
}

/// Answers with the request's own bytes.
struct Echo;

impl Handler for Echo {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        out.bytes(request.message)
            .map_err(|_| RemoteException::default())
    }
}

/// Answers a recovery's start, with a response or with nothing.
struct Started(bool);

impl Handler for Started {
    fn handle(&self, _: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        if self.0 {
            RecoveryResponse::default()
                .write(out)
                .map_err(|_| RemoteException::default())?;
        }
        Ok(())
    }
}

fn server(start_answers: bool) -> (Server, DiscoveryNode) {
    let mut handlers = Handlers::new();
    for action in [ECHO, AUTO_PUT, REPORTED] {
        handlers.insert(action.to_owned(), Arc::new(Echo) as Arc<dyn Handler>);
    }
    handlers.insert(
        START_RECOVERY.to_owned(),
        Arc::new(Started(start_answers)) as Arc<dyn Handler>,
    );
    let config = ServerConfig::new(node(9300), "cluster", 4);
    let address: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let server = Server::bind(address, config, budget(), handlers).unwrap();
    let port = i32::from(server.address().port());
    (server, node(port))
}

fn client() -> Arc<Client> {
    Arc::new(Client::new(ClientConfig::default(), budget()))
}

fn deadline() -> Instant {
    let now = Instant::now();
    now.checked_add(Duration::from_secs(10)).unwrap_or(now)
}

fn start(to: &DiscoveryNode) -> StartRecoveryRequest {
    StartRecoveryRequest {
        parent: TaskId::EMPTY,
        recovery_id: 1,
        shard: ShardId {
            index: Index {
                name: "logs".into(),
                uuid: "u".into(),
            },
            id: 0,
        },
        target_allocation_id: "r1".into(),
        source_node: to.clone(),
        target_node: node(1),
        metadata: oss_stock_wire::gateway::store::MetadataSnapshot::default(),
        primary_relocation: false,
        starting_seq_no: -2,
    }
}

#[test]
fn a_peer_call_sends_the_body_and_gives_the_answer_s_bytes() {
    let (_server, to) = server(true);
    let peers = Peers(client());
    let body = [0_u8, 1, 2, 3, 42];
    assert_eq!(peers.call(&to, ECHO, &body, deadline()).unwrap(), body);
}

#[test]
fn a_node_with_no_port_a_socket_can_take_is_not_reached() {
    let to = node(70_000);
    let peers = Peers(client());
    assert!(matches!(
        peers.call(&to, ECHO, &[], deadline()),
        Err(CallError::Unreached)
    ));
    let starts = Starts(client());
    assert!(matches!(
        starts.start(&to, &start(&to), &|| false),
        Err(CallError::Unreached)
    ));
    assert!(
        Reports(client())
            .send(&to, REPORTED, &[], &|| false)
            .is_err()
    );
    assert!(matches!(
        Puts(client()).put(&to, &[], deadline(), &|| false),
        Err(CallError::WrongPeer(_))
    ));
    assert!(matches!(
        NoPeers.call(&node(9300), ECHO, &[], deadline()),
        Err(CallError::Unreached)
    ));
}

#[test]
fn a_recovery_start_ends_with_the_primary_s_answer_and_one_that_does_not_read_fails() {
    let (_server, to) = server(true);
    let starts = Starts(client());
    starts.start(&to, &start(&to), &|| false).unwrap();
    let (_other, empty) = server(false);
    match starts.start(&empty, &start(&empty), &|| false) {
        Err(CallError::Remote(e)) => {
            assert_eq!(
                e.kind,
                Some(ExceptionKind::Jdk(14)),
                "java.lang.IllegalStateException"
            );
            assert!(
                e.message
                    .as_deref()
                    .is_some_and(|m| m.starts_with("the start recovery answer did not read")),
                "{e:?}"
            );
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_shard_report_and_a_mapping_update_reach_the_manager() {
    let (_server, to) = server(true);
    Reports(client())
        .send(&to, REPORTED, &[1, 2, 3], &|| false)
        .unwrap();
    Puts(client())
        .put(&to, &[1, 2, 3], deadline(), &|| false)
        .unwrap();
    // A manager gone: the report says why in words.
    let gone = node(1);
    let why = Reports(client())
        .send(&gone, REPORTED, &[], &|| true)
        .unwrap_err();
    assert!(!why.is_empty());
}
