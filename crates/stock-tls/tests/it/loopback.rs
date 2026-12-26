//! A server and client given the member's TLS: calls go through, a peer the plugin would
//! refuse is refused, and every request names the cluster.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_stock_tls::{
    DEFAULT_NODE_OID, ORIGIN_HEADER, Pems, REMOTE_CLUSTER_HEADER, StockTls, TlsSettings,
};
use oss_transport::client::{Call, CallError, Client, ClientConfig, PeerId};
use oss_transport::exception::RemoteException;
use oss_transport::node::{DiscoveryNode, NodeRole, TransportAddress};
use oss_transport::secure::Security;
use oss_transport::server::{Handler, Handlers, Request, Server, ServerConfig};
use oss_transport::stream::{Input, Output, TaskId};
use oss_transport::version::WireVersion;

use crate::certs::{Ca, Leaf};

const MIB: usize = 1024 * 1024;
const FRAME: usize = 16 * MIB;
const CLUSTER: &str = "oss-stock-rig";

fn budget() -> MemoryBudget {
    MemoryBudget::new(
        &BudgetConfig::new(512 * MIB)
            .with_pool(Pool::Transport, 512 * MIB)
            .unwrap(),
    )
}

fn node() -> DiscoveryNode {
    DiscoveryNode {
        name: "stock-0".into(),
        id: "node-0".into(),
        ephemeral_id: "eph-0".into(),
        host_name: "127.0.0.1".into(),
        host_address: "127.0.0.1".into(),
        address: TransportAddress {
            ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            host: "127.0.0.1".into(),
            port: 9300,
        },
        stream_address: None,
        attributes: vec![],
        roles: vec![NodeRole::data()],
        version: WireVersion::SHELL,
    }
}

/// Answers the message after the task id, as sent.
struct Echo;

impl Handler for Echo {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let mut input = Input::new(request.message);
        TaskId::read(&mut input).map_err(|_| RemoteException::status("bad", "BAD_REQUEST"))?;
        out.bytes(input.rest())
            .map_err(|_| RemoteException::status("big", "INTERNAL_SERVER_ERROR"))
    }
}

/// Answers the cluster and origin headers the request carried.
struct Cluster;

impl Handler for Cluster {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let value = request
            .variable
            .header(REMOTE_CLUSTER_HEADER)
            .unwrap_or("none");
        let plugin_headers = request
            .variable
            .request_headers
            .iter()
            .filter(|(k, _)| k.starts_with("_opendistro_security_"))
            .count();
        let big = |_| RemoteException::status("big", "INTERNAL_SERVER_ERROR");
        out.string(value).map_err(big)?;
        let origin = request.variable.header(ORIGIN_HEADER).unwrap_or("none");
        out.string(origin).map_err(big)?;
        out.vint(i32::try_from(plugin_headers).unwrap_or(i32::MAX))
            .map_err(big)
    }
}

fn tls(ca: &Ca, leaf: &Leaf, nodes_dn: &[&str], verify_hostname: bool) -> Security {
    StockTls::new(&TlsSettings {
        pems: Pems {
            certificate: leaf.certificate.clone().into_bytes(),
            key: leaf.key.clone().into_bytes(),
            trusted_cas: ca.pem.clone().into_bytes(),
        },
        nodes_dn: nodes_dn.iter().map(|s| (*s).to_owned()).collect(),
        node_oid: DEFAULT_NODE_OID.into(),
        verify_hostname,
        cluster: CLUSTER.into(),
    })
    .unwrap()
    .security()
}

fn server(budget: &MemoryBudget, security: Security) -> Server {
    server_with(budget, security, |_| {})
}

fn server_with(
    budget: &MemoryBudget,
    security: Security,
    tune: impl FnOnce(&mut ServerConfig),
) -> Server {
    let mut handlers: Handlers = HashMap::new();
    handlers.insert("test:echo".into(), Arc::new(Echo));
    handlers.insert("test:cluster".into(), Arc::new(Cluster));
    let mut config = ServerConfig::new(node(), CLUSTER, 4);
    config.max_frame_bytes = MIB;
    config.security = Some(security);
    tune(&mut config);
    Server::bind(
        "127.0.0.1:0".parse().unwrap(),
        config,
        budget.clone(),
        handlers,
    )
    .unwrap()
}

fn client(budget: &MemoryBudget, security: Option<Security>) -> Client {
    Client::new(
        ClientConfig {
            security,
            ..ClientConfig::default()
        },
        budget.clone(),
    )
}

fn peer(server: &Server) -> PeerId {
    PeerId {
        address: server.address(),
        ephemeral_id: Some("eph-0".into()),
        zone: None,
    }
}

fn send_within(
    client: &Client,
    server: &Server,
    payload: &[u8],
    within: Duration,
) -> Result<Vec<u8>, CallError> {
    let call = Call {
        action: "test:echo",
        headers: &[],
        compress: false,
        deadline: Instant::now() + within,
    };
    client
        .call(&peer(server), call, |o| {
            TaskId::EMPTY.write(o)?;
            o.bytes(payload)
        })
        .map(|a| a.message().to_vec())
}

fn send(
    client: &Client,
    server: &Server,
    action: &'static str,
    payload: &[u8],
    compress: bool,
) -> Result<Vec<u8>, CallError> {
    let call = Call {
        action,
        headers: &[],
        compress,
        deadline: Instant::now() + Duration::from_secs(5),
    };
    client
        .call(&peer(server), call, |o| {
            TaskId::EMPTY.write(o)?;
            o.bytes(payload)
        })
        .map(|a| a.message().to_vec())
}

/// A server for nodes named `CN=node-*` and a client holding a node certificate.
fn nodes() -> (Ca, Leaf, Leaf) {
    let ca = Ca::new("rig ca");
    let server = ca.leaf("node-0", "Rig", true);
    let member = ca.leaf("node-rust", "Rig", true);
    (ca, server, member)
}

// docs/specs/stock-transport-tls AC-1
#[test]
fn calls_go_through_tls_plain_compressed_and_large() {
    let (ca, s, m) = nodes();
    let budget = budget();
    let server = server(&budget, tls(&ca, &s, &["CN=node-*"], true));
    let client = client(&budget, Some(tls(&ca, &m, &[], true)));
    assert_eq!(
        send(&client, &server, "test:echo", b"hello", false).unwrap(),
        b"hello"
    );
    let big: Vec<u8> = (0..900_000u32).map(|i| (i % 251) as u8).collect();
    assert_eq!(
        send(&client, &server, "test:echo", &big, true).unwrap(),
        big
    );
    assert_eq!(
        send(&client, &server, "test:echo", &big, false).unwrap(),
        big
    );
    assert_eq!(client.sockets(), 1);
}

// docs/specs/stock-transport-tls AC-4
#[test]
fn every_request_names_the_cluster_and_its_own_node_as_origin() {
    let (ca, s, m) = nodes();
    let budget = budget();
    let server = server(&budget, tls(&ca, &s, &["CN=node-*"], true));
    let client = client(&budget, Some(tls(&ca, &m, &[], true)));
    let answer = send(&client, &server, "test:cluster", b"", false).unwrap();
    let mut input = Input::new(&answer);
    assert_eq!(input.string("cluster").unwrap(), CLUSTER);
    // Without it, the plugin refuses a request carrying no user, as a mapping
    // update is: "No user found for indices:admin/mapping/auto_put".
    assert_eq!(input.string("origin").unwrap(), "LOCAL");
    assert_eq!(
        input.vint("headers").unwrap(),
        2,
        "no other plugin header is sent"
    );
}

fn refused_before_answering(result: Result<Vec<u8>, CallError>) {
    match result {
        Err(CallError::Remote(e)) => panic!("answered: {e:?}"),
        Err(_) => {}
        Ok(_) => panic!("answered"),
    }
}

// docs/specs/stock-transport-tls AC-2
#[test]
fn a_peer_outside_the_trusted_cas_or_without_tls_is_refused_at_the_handshake() {
    let (ca, s, _) = nodes();
    let budget = budget();
    let server = server(&budget, tls(&ca, &s, &["CN=node-*"], true));
    let other = Ca::new("other ca");
    let stranger = other.leaf("node-9", "Rig", true);
    refused_before_answering(send(
        &client(&budget, Some(tls(&other, &stranger, &[], true))),
        &server,
        "test:echo",
        b"x",
        false,
    ));
    refused_before_answering(send(
        &client(&budget, None),
        &server,
        "test:echo",
        b"x",
        false,
    ));
}

// docs/specs/stock-transport-tls AC-2
#[test]
fn a_server_certificate_not_naming_the_address_is_refused_unless_hostnames_are_not_checked() {
    let ca = Ca::new("rig ca");
    let elsewhere = ca.leaf("node-0", "Rig", false);
    let member = ca.leaf("node-rust", "Rig", true);
    let budget = budget();
    let server = server(&budget, tls(&ca, &elsewhere, &["CN=node-*"], true));
    refused_before_answering(send(
        &client(&budget, Some(tls(&ca, &member, &[], true))),
        &server,
        "test:echo",
        b"x",
        false,
    ));
    let lenient = client(&budget, Some(tls(&ca, &member, &[], false)));
    assert_eq!(
        send(&lenient, &server, "test:echo", b"x", false).unwrap(),
        b"x"
    );
}

// docs/specs/stock-transport-tls AC-3
#[test]
fn a_peer_not_named_a_node_is_refused_for_every_request() {
    let (ca, s, _) = nodes();
    let budget = budget();
    let server = server(&budget, tls(&ca, &s, &["CN=node-*"], true));
    let admin = ca.leaf("admin", "Rig", true);
    let client = client(&budget, Some(tls(&ca, &admin, &[], true)));
    let failure = match send(&client, &server, "test:echo", b"x", false) {
        Err(CallError::Remote(e)) => e,
        other => panic!("expected the plugin's refusal, got {other:?}"),
    };
    assert_eq!(
        failure.root().message.as_deref(),
        Some(
            "Node presenting certificate with SSL Principal {CN=admin,O=Rig} could not securely \
             connect to the cluster. Please ensure the principal is correct and present in the \
             nodes_dn list."
        )
    );
}

// docs/specs/stock-transport-tls AC-1
#[test]
fn several_threads_send_sixteen_mib_frames_at_once() {
    let (ca, s, m) = nodes();
    let budget = budget();
    let server = server_with(&budget, tls(&ca, &s, &["CN=node-*"], true), |c| {
        c.max_frame_bytes = FRAME + MIB;
    });
    let client = Arc::new(client(&budget, Some(tls(&ca, &m, &[], true))));
    let server = Arc::new(server);
    let threads: Vec<_> = (0..4u8)
        .map(|t| {
            let (client, server) = (Arc::clone(&client), Arc::clone(&server));
            std::thread::spawn(move || {
                let payload: Vec<u8> = (0..FRAME - 64).map(|i| (i % 251) as u8 ^ t).collect();
                let answer =
                    send_within(&client, &server, &payload, Duration::from_secs(120)).unwrap();
                assert!(answer == payload, "thread {t}");
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
}

// docs/specs/stock-transport-tls AC-2
#[test]
fn a_peer_that_stalls_in_the_handshake_is_given_up() {
    let (ca, s, _) = nodes();
    let budget = budget();
    let server = server_with(&budget, tls(&ca, &s, &["CN=node-*"], true), |c| {
        c.handshake_timeout = Duration::from_millis(300);
    });
    let silent = std::net::TcpStream::connect(server.address().to_string()).unwrap();
    let start = Instant::now();
    assert!(wait_for(|| server.channels() == 1, Duration::from_secs(5)));
    assert!(wait_for(|| server.channels() == 0, Duration::from_secs(10)));
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );
    drop(silent);
}

// docs/specs/stock-transport-tls AC-2
#[test]
fn a_peer_with_no_client_certificate_is_refused() {
    use rustls::pki_types::pem::PemObject;
    use std::io::{Read, Write};
    let (ca, s, _) = nodes();
    let budget = budget();
    let server = server(&budget, tls(&ca, &s, &["CN=node-*"], true));
    let mut roots = rustls::RootCertStore::empty();
    for c in rustls::pki_types::CertificateDer::pem_slice_iter(ca.pem.as_bytes()) {
        roots.add(c.unwrap()).unwrap();
    }
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(roots)
    .with_no_client_auth();
    let name = rustls::pki_types::ServerName::IpAddress(Ipv4Addr::LOCALHOST.into());
    let mut tls = rustls::ClientConnection::new(Arc::new(config), name).unwrap();
    let mut socket = std::net::TcpStream::connect(server.address().to_string()).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut stream = rustls::Stream::new(&mut tls, &mut socket);
    let _ = stream.write_all(b"ES");
    let mut buf = [0u8; 16];
    match stream.read(&mut buf) {
        Ok(0) | Err(_) => {}
        Ok(n) => panic!("a peer without a certificate read {n} bytes"),
    }
    assert!(wait_for(|| server.channels() == 0, Duration::from_secs(10)));
}

fn wait_for(mut cond: impl FnMut() -> bool, within: Duration) -> bool {
    let until = Instant::now() + within;
    while Instant::now() < until {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    cond()
}

// docs/specs/stock-transport-tls AC-2
#[test]
fn a_server_that_never_answers_the_handshake_is_given_up_by_the_deadline() {
    let (ca, _, m) = nodes();
    let budget = budget();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let held = std::thread::spawn(move || listener.accept().map(|(s, _)| s));
    let client = client(&budget, Some(tls(&ca, &m, &[], true)));
    let peer = PeerId {
        address,
        ephemeral_id: None,
        zone: None,
    };
    let call = Call {
        action: "test:echo",
        headers: &[],
        compress: false,
        deadline: Instant::now() + Duration::from_millis(500),
    };
    let start = Instant::now();
    let result = client.call(&peer, call, |o| TaskId::EMPTY.write(o));
    assert!(
        matches!(result, Err(CallError::Unreached | CallError::Timeout)),
        "{:?}",
        result.err()
    );
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );
    drop(held.join());
}
