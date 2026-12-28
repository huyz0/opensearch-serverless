#![allow(missing_docs)]
//! TLS with ALPN: `h2` for an HTTP/2 client, `http/1.1` for the rest, and refusals at start.

use crate::support;

use std::path::PathBuf;
use std::sync::Arc;

use oss_edge::{Edge, EdgeConfig, EdgeError};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use support::{State, WORKERS, h2_request, start};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::TlsConnector;

struct Pair {
    cert: PathBuf,
    key: PathBuf,
    der: rustls::pki_types::CertificateDer<'static>,
}

fn pair(tag: &str) -> Pair {
    let made = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).expect("cert");
    let dir = std::env::temp_dir().join(format!("oss-edge-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let (cert, key) = (dir.join("cert.pem"), dir.join("key.pem"));
    std::fs::write(&cert, made.cert.pem()).expect("cert file");
    std::fs::write(&key, made.key_pair.serialize_pem()).expect("key file");
    Pair {
        cert,
        key,
        der: made.cert.der().clone(),
    }
}

fn config(upstream: std::net::SocketAddr, p: &Pair) -> EdgeConfig {
    let mut c = EdgeConfig::new(upstream, WORKERS);
    c.tls = Some("127.0.0.1:0".parse().expect("addr"));
    c.cert = Some(p.cert.clone());
    c.key = Some(p.key.clone());
    c
}

fn connector(p: &Pair, alpn: &[&[u8]]) -> TlsConnector {
    let mut roots = RootCertStore::empty();
    roots.add(p.der.clone()).expect("root");
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut c = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    c.alpn_protocols = alpn.iter().map(|a| a.to_vec()).collect();
    TlsConnector::from(Arc::new(c))
}

#[tokio::test(flavor = "multi_thread")]
async fn an_h2_client_gets_h2_and_an_http1_client_gets_http1_with_the_same_answer() {
    let state = Arc::new(State::default());
    let (server, budget, upstream) = start(&state);
    let p = pair("alpn");
    let edge = Edge::start(config(upstream, &p), &budget).expect("starts");
    let addr = edge.tls_addr().expect("bound");
    let name = ServerName::try_from("localhost").expect("name");

    let tcp = tokio::net::TcpStream::connect(addr).await.expect("tcp");
    let tls = connector(&p, &[b"h2", b"http/1.1"])
        .connect(name.clone(), tcp)
        .await
        .expect("tls");
    assert_eq!(tls.get_ref().1.alpn_protocol(), Some(b"h2".as_slice()));
    let (mut send, conn) = h2::client::handshake(tls).await.expect("h2");
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let over2 = h2_request(&mut send, "GET", "https://localhost/", None)
        .await
        .expect("h2 answer");

    let tcp = tokio::net::TcpStream::connect(addr).await.expect("tcp");
    let mut tls = connector(&p, &[b"http/1.1"])
        .connect(name, tcp)
        .await
        .expect("tls");
    assert_eq!(
        tls.get_ref().1.alpn_protocol(),
        Some(b"http/1.1".as_slice())
    );
    tls.write_all(b"GET / HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n")
        .await
        .expect("write");
    let mut raw = Vec::new();
    let _ = tls.read_to_end(&mut raw).await;
    let text = String::from_utf8_lossy(&raw).into_owned();
    assert!(text.starts_with("HTTP/1.1 200 "), "{text}");
    assert!(
        text.ends_with(std::str::from_utf8(&over2.body).expect("utf8")),
        "{text}"
    );
    assert_eq!(over2.status, 200);
    edge.shutdown();
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plain_client_to_the_tls_port_is_not_served() {
    let state = Arc::new(State::default());
    let (server, budget, upstream) = start(&state);
    let p = pair("plain");
    let mut c = config(upstream, &p);
    c.handshake_timeout = std::time::Duration::from_millis(300);
    let edge = Edge::start(c, &budget).expect("starts");
    let mut tcp = tokio::net::TcpStream::connect(edge.tls_addr().expect("bound"))
        .await
        .expect("tcp");
    tcp.write_all(b"GET / HTTP/1.1\r\nhost: x\r\n\r\n")
        .await
        .expect("write");
    let mut raw = Vec::new();
    let _ =
        tokio::time::timeout(std::time::Duration::from_secs(5), tcp.read_to_end(&mut raw)).await;
    assert!(
        !String::from_utf8_lossy(&raw).contains("200 OK"),
        "clear text must not reach the server"
    );
    edge.shutdown();
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_unreadable_or_mismatched_certificate_refuses_to_start() {
    let state = Arc::new(State::default());
    let (server, budget, upstream) = start(&state);
    let p = pair("good");
    let other = pair("other");
    let mut missing = config(upstream, &p);
    missing.cert = Some(p.cert.with_file_name("absent.pem"));
    let mut mismatched = config(upstream, &p);
    mismatched.key = Some(other.key.clone());
    let mut empty = config(upstream, &p);
    let blank = p.cert.with_file_name("blank.pem");
    std::fs::write(&blank, "").expect("blank");
    empty.cert = Some(blank);
    assert_eq!(oss_edge::check_certificate(&p.cert, &p.key), Ok(()));
    for (name, c) in [
        ("missing", missing),
        ("mismatched", mismatched),
        ("empty", empty),
    ] {
        let (cert, key) = (c.cert.clone().unwrap(), c.key.clone().unwrap());
        let checked = oss_edge::check_certificate(&cert, &key);
        assert!(checked.is_err(), "{name}: checked before a start");
        let r = Edge::start(c, &budget);
        assert!(
            matches!(&r, Err(EdgeError::Tls(m)) if m.contains("edge")),
            "{name}: {:?}",
            r.err()
        );
    }
    server.shutdown();
}

// docs/specs/security-parity AC-61
#[tokio::test(flavor = "multi_thread")]
async fn the_edge_lists_its_certificates_only_when_a_listener_serves_tls() {
    let state = Arc::new(State::default());
    let (server, budget, upstream) = start(&state);
    let p = pair("certs");
    let edge = Edge::start(config(upstream, &p), &budget).expect("starts");
    let listed = edge.certificates().expect("a TLS listener");
    assert_eq!(listed.len(), 1);
    assert!(listed[0].has_private_key);
    assert_eq!(listed[0].san, "[[2, localhost]]");
    edge.shutdown();
    let mut h3 = config(upstream, &p);
    h3.tls = None;
    h3.h3 = Some("127.0.0.1:0".parse().expect("addr"));
    let edge = Edge::start(h3, &budget).expect("starts");
    assert_eq!(
        edge.certificates().map(|c| c.len()),
        Some(1),
        "HTTP/3 serves TLS too"
    );
    edge.shutdown();
    let mut clear = config(upstream, &p);
    clear.tls = None;
    clear.h2c = Some("127.0.0.1:0".parse().expect("addr"));
    let edge = Edge::start(clear, &budget).expect("starts");
    assert!(
        edge.certificates().is_none(),
        "a certificate no listener serves is not listed"
    );
    edge.shutdown();
    server.shutdown();
}

#[derive(Default)]
struct Output {
    stop: Arc<std::sync::atomic::AtomicBool>,
    wakers: std::sync::Mutex<Vec<oss_edge::OutputWaker>>,
    registered: Arc<()>,
    /// A deadline every permit carries, in wall-clock milliseconds.
    deadline: Option<u64>,
}

impl std::fmt::Debug for Output {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Output")
    }
}

impl Output {
    /// Revokes every registration and wakes their connections.
    fn revoke(&self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        for wake in self.wakers.lock().unwrap().iter() {
            wake();
        }
    }
}

struct Permit {
    _registered: Arc<()>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    deadline: Option<u64>,
}

fn wall_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

impl oss_edge::OutputPermit for Permit {
    fn active(&self) -> bool {
        !self.stop.load(std::sync::atomic::Ordering::Acquire)
            && self.deadline.is_none_or(|end| wall_millis() < end)
    }
    fn deadline_millis(&self) -> Option<u64> {
        self.deadline
    }
}

impl oss_edge::OutputGate for Output {
    fn register(
        &self,
        _: std::net::SocketAddr,
        wake: oss_edge::OutputWaker,
    ) -> Option<Box<dyn oss_edge::OutputPermit>> {
        self.wakers.lock().unwrap().push(wake);
        Some(Box::new(Permit {
            _registered: self.registered.clone(),
            stop: self.stop.clone(),
            deadline: self.deadline,
        }))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_output_cancels_both_tls_drivers_and_releases_their_guards() {
    use std::time::Duration;
    let state = Arc::new(State::default());
    let (_server, budget, upstream) = start(&state);
    let p = pair("branch-output");
    let mut cfg = config(upstream, &p);
    let gate = Arc::new(Output::default());
    cfg.output_gate = Some(gate.clone());
    let edge = Edge::start(cfg, &budget).unwrap();
    let addr = edge.tls_addr().unwrap();
    let name = ServerName::try_from("localhost").unwrap();
    let connect = |alpn| {
        let client = connector(&p, &[alpn]);
        let host = name.clone();
        async move {
            client
                .connect(host, tokio::net::TcpStream::connect(addr).await.unwrap())
                .await
                .unwrap()
        }
    };
    let mut http = connect(b"http/1.1").await;
    http.write_all(b"GET / HTTP/1.1\r\n").await.unwrap();
    let tls = connect(b"h2").await;
    let (mut send, conn) = h2::client::handshake(tls).await.unwrap();
    let driver = tokio::spawn(conn);
    assert_eq!(
        h2_request(&mut send, "GET", "https://localhost/", None)
            .await
            .unwrap()
            .status,
        200
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        while Arc::strong_count(&gate.registered) != 3 {
            tokio::task::yield_now().await;
        }
        gate.revoke();
        assert!(matches!(http.read(&mut [0; 1]).await, Ok(0) | Err(_)));
        let _ = driver.await.unwrap();
        while Arc::strong_count(&gate.registered) != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

/// A permit's own deadline closes its connection with nothing waking it:
/// the edge sleeps until the deadline rather than polling the permit.
#[tokio::test(flavor = "multi_thread")]
async fn an_output_deadline_closes_the_connection_unwoken() {
    use std::time::Duration;
    let state = Arc::new(State::default());
    let (_server, budget, upstream) = start(&state);
    let p = pair("branch-deadline");
    let mut cfg = config(upstream, &p);
    let gate = Arc::new(Output {
        deadline: Some(wall_millis() + 300),
        ..Output::default()
    });
    cfg.output_gate = Some(gate.clone());
    let edge = Edge::start(cfg, &budget).unwrap();
    let addr = edge.tls_addr().unwrap();
    let name = ServerName::try_from("localhost").unwrap();
    let client = connector(&p, &[b"http/1.1"]);
    let mut http = client
        .connect(name, tokio::net::TcpStream::connect(addr).await.unwrap())
        .await
        .unwrap();
    http.write_all(b"GET / HTTP/1.1\r\n").await.unwrap();
    let started = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(5), async {
        assert!(matches!(http.read(&mut [0; 1]).await, Ok(0) | Err(_)));
        while Arc::strong_count(&gate.registered) != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(started.elapsed() < Duration::from_secs(4));
    assert!(gate.wakers.lock().unwrap().len() == 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sole_client_edge_passes_http1_past_its_streams_to_the_servers_own_bound() {
    let state = Arc::new(State::default());
    let (server, budget, upstream) = start(&state);
    let p = pair("sole");
    let mut c = config(upstream, &p);
    c.sole_client = true;
    // The support server holds 64 connections; the edge holds more.
    c.max_connections = 80;
    let edge = Edge::start(c, &budget).expect("starts");
    let addr = edge.tls_addr().expect("bound");
    let name = ServerName::try_from("localhost").expect("name");
    let client = connector(&p, &[b"http/1.1"]);

    let mut held = Vec::new();
    for _ in 0..64 {
        let tcp = tokio::net::TcpStream::connect(addr).await.expect("tcp");
        let mut tls = client.connect(name.clone(), tcp).await.expect("tls");
        tls.write_all(b"GET / HTTP/1.1\r\nhost: localhost\r\n\r\n")
            .await
            .expect("write");
        let mut head = [0u8; 12];
        tls.read_exact(&mut head)
            .await
            .expect("an answer past the edge's streams");
        assert_eq!(&head, b"HTTP/1.1 200", "{}", String::from_utf8_lossy(&head));
        held.push(tls);
    }
    let tcp = tokio::net::TcpStream::connect(addr).await.expect("tcp");
    let mut past = client.connect(name, tcp).await.expect("tls");
    past.write_all(b"GET / HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n")
        .await
        .expect("write");
    let mut raw = Vec::new();
    let _ = past.read_to_end(&mut raw).await;
    let text = String::from_utf8_lossy(&raw).into_owned();
    // The server either frees an idle connection for it or refuses it with
    // its 503; the edge never closes it unanswered.
    assert!(
        text.starts_with("HTTP/1.1 200 ") || text.starts_with("HTTP/1.1 503 "),
        "{text}"
    );
    drop(held);
    edge.shutdown();
    server.shutdown();
}
