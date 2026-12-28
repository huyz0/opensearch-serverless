#![allow(missing_docs)]
//! docs/specs/security-parity slice 3a: every transport the front serves opens its upstream
//! connection with the preface, so the server sees the client's address and how it came
//! (ADR 0140).

use crate::support;

use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use oss_edge::{Edge, EdgeConfig, Secret};
use oss_rest::{
    Admission, Guard, Identity, JSON, Method, Request, Response, Router, Server, ServerConfig,
    TrustedSecret, Verdict,
};
use support::{WORKERS, budget, grpc_call, grpc_frame, h2c, quic};

const SECRET: &str = "per-process-secret-for-the-preface";

/// Names each request by what the edge vouched for: `address/transport`, or `-`.
struct Vouched;

impl Guard for Vouched {
    fn admit(&self, req: &Admission<'_>) -> Verdict {
        let name = match (req.remote_address(), req.transport()) {
            (Some(addr), Some(t)) => format!("{}/{t:?}", addr.ip()),
            _ => "-".to_owned(),
        };
        Verdict::Allow(Some(Identity::stored(name.into())))
    }
}

fn server(seen: &Arc<Mutex<Vec<String>>>) -> (Server, oss_mem::MemoryBudget, std::net::SocketAddr) {
    let budget = budget(256 << 20);
    let health = Arc::clone(seen);
    let router = Router::new()
        .route(
            Method::Get,
            "/who",
            &[],
            |req: &mut Request<'_>, resp: &mut Response<'_>| {
                let body = format!("{{\"who\":\"{}\"}}", req.principal().unwrap_or("?"));
                resp.send(200, JSON, body.as_bytes())
            },
        )
        .expect("route")
        .route(
            Method::Get,
            "/_cluster/health",
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                let who = req.principal().unwrap_or("?").to_owned();
                health.lock().expect("lock").push(who);
                resp.send(200, JSON, br#"{"status":"green"}"#)
            },
        )
        .expect("route")
        .with_guard(Arc::new(Vouched))
        .with_trusted_subject(TrustedSecret::new(SECRET));
    let config = ServerConfig {
        workers: WORKERS,
        max_connections: 64,
        body_buffers: 16,
        ..ServerConfig::default()
    };
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let server = Server::start(listener, config, router, &budget).expect("starts");
    let addr = server.local_addr();
    (server, budget, addr)
}

// docs/specs/security-parity AC-15
#[tokio::test(flavor = "multi_thread")]
async fn grpc_and_h3_calls_carry_the_client_address_and_transport() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (server, budget, upstream) = server(&seen);
    let p = quic::pair("preface");
    // gRPC in plain text, so it has an edge of its own; h3 needs the certificate.
    let mut g = EdgeConfig::new(upstream, WORKERS);
    g.grpc = Some("127.0.0.1:0".parse().expect("addr"));
    g.grpc_max_message = 64 * 1024;
    g.trusted_secret = Some(Secret::new(SECRET));
    let grpc_edge = Edge::start(g, &budget).expect("starts");
    let mut c = EdgeConfig::new(upstream, WORKERS);
    c.h3 = Some("127.0.0.1:0".parse().expect("addr"));
    c.cert = Some(p.cert.clone());
    c.key = Some(p.key.clone());
    c.trusted_secret = Some(Secret::new(SECRET));
    let edge = Edge::start(c, &budget).expect("starts");

    let mut send = h2c(grpc_edge.grpc_addr().expect("bound")).await;
    let reply = grpc_call(
        &mut send,
        "/grpc.health.v1.Health/Check",
        &[],
        grpc_frame(0, b""),
    )
    .await
    .expect("reply");
    assert_eq!(reply.grpc_status, Some(0));
    assert_eq!(seen.lock().expect("lock").clone(), vec!["127.0.0.1/Grpc"]);

    let endpoint = quic::endpoint(&p, &[b"h3"]);
    let (_conn, mut h3) = quic::connect(&endpoint, edge.h3_addr().expect("bound")).await;
    let answer = quic::request(&mut h3, "GET", "https://example:9200/who", None)
        .await
        .expect("h3 answer");
    let body = String::from_utf8_lossy(&answer.body);
    assert!(body.contains(r#""who":"127.0.0.1/H3""#), "{body}");
    edge.shutdown();
    grpc_edge.shutdown();
    server.shutdown();
}

// docs/specs/security-parity AC-15
#[test]
fn a_secret_needs_a_loopback_upstream_even_without_client_certificates() {
    let mut c = EdgeConfig::new("10.1.2.3:9200".parse().expect("addr"), WORKERS);
    c.h2c = Some("127.0.0.1:0".parse().expect("addr"));
    assert!(c.validate().is_ok(), "no secret, any upstream");
    c.trusted_secret = Some(Secret::new(SECRET));
    assert!(c.validate().is_err(), "the secret would cross a network");
    c.upstream = "127.0.0.1:9200".parse().expect("addr");
    assert!(c.validate().is_ok());
}
