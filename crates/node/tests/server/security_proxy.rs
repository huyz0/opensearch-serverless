//! docs/specs/security-parity slice 3b: the trusted-proxy domain (`proxy`, `extended-proxy`)
//! proven by a listed certificate name or the proxy secret over an edge-vouched connection,
//! the headers it reads taken out of every request, and anonymous login (ADR 0140).

// ARITH: small fixed sizes in a test; no overflow.
#![allow(clippy::arithmetic_side_effects)]

use crate::security_authn::{ADMIN, API};
use crate::support;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use oss_blob::{BlobStore, Emulator};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::security_auth::{AuthGuard, Authenticator};
use oss_node::security_route::SecurityService;
use oss_node::security_setting::{FrontSettings, ProxySettings, SecretDigest};
use oss_node::security_state::{Clock, SecurityState};
use oss_rest::{JSON, Method, Request, Response, Router, Server, TrustedSecret};
use serde_json::Value;

const BUF: usize = 1 << 16;
const EDGE: &str = "the-edge-process-secret";
const PROXY_SECRET: &str = "0123456789abcdef0123456789abcdef-proxy";
const SIGNATURE: [u8; 12] = *b"\r\n\r\n\0\r\nQUIT\n";
pub(crate) const AUTHINFO: &str = "/_plugins/_security/authinfo";

pub(crate) struct Rig {
    server: Server,
    now: Arc<AtomicU64>,
}

fn digest(secret: &str) -> SecretDigest {
    let d = ring::digest::digest(&ring::digest::SHA256, secret.as_bytes());
    let mut bytes = [0u8; 32];
    bytes.copy_from_slice(d.as_ref());
    SecretDigest(bytes)
}

fn proxy(attr_prefix: Option<&str>) -> ProxySettings {
    ProxySettings {
        subjects: vec![Box::from("nginx")],
        secret: Some(digest(PROXY_SECRET)),
        user_header: "x-proxy-user".to_owned(),
        roles_header: "x-proxy-roles".to_owned(),
        separator: ",".to_owned(),
        attr_prefix: attr_prefix.map(str::to_owned),
    }
}

/// A node whose guard has `front`, sharing `EDGE` with a front, plus `/echo` answering the
/// proxy headers a handler sees.
pub(crate) fn rig(front: &FrontSettings) -> Rig {
    let store = Arc::new(Emulator::new(1 << 28, 5));
    let now = Arc::new(AtomicU64::new(1_000_000));
    let clock: Clock = {
        let now = Arc::clone(&now);
        Arc::new(move || now.load(Ordering::SeqCst))
    };
    let blobs = store as Arc<dyn BlobStore>;
    let budget = MemoryBudget::new(
        &BudgetConfig::new(128 << 20)
            .with_pool(Pool::RequestBodies, 64 << 20)
            .expect("fits"),
    );
    let hash = bcrypt::hash("Adm1n!Password", 4).expect("hashes");
    let state = Arc::new(
        SecurityState::new(
            &blobs,
            "",
            BUF,
            10_000,
            ("admin".to_owned(), hash),
            &budget,
            Arc::clone(&clock),
        )
        .expect("state"),
    );
    let service = Arc::new(
        SecurityService::new(&blobs, "", BUF, 4)
            .expect("service")
            .with_state(Arc::clone(&state)),
    );
    let auth = Authenticator::new(Arc::clone(&state), Arc::clone(&clock))
        .with_front(front, Arc::clone(&clock));
    let echo = |req: &mut Request<'_>, resp: &mut Response<'_>| {
        let seen: Vec<String> = [
            "x-proxy-user",
            "x-proxy-roles",
            "x-proxy-ext-dept",
            "x-oss-proxy-secret",
            "x-forwarded-for",
        ]
        .iter()
        .map(|h| format!("{h}={}", req.header(h).unwrap_or("-")))
        .collect();
        resp.send(
            200,
            JSON,
            serde_json::to_string(&seen).expect("json").as_bytes(),
        )
    };
    let router = oss_node::security_route::all(Router::new(), &service, &state).expect("routes");
    let router = router
        .route(Method::Get, "/echo", &[], echo)
        .expect("route");
    let router = oss_node::security_proxy::proxy_headers(router, &auth);
    let router = router
        .with_guard(Arc::new(AuthGuard(Arc::new(auth), None)))
        .with_trusted_subject(TrustedSecret::new(EDGE));
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    Rig { server, now }
}

/// A preface for 198.51.100.4:7000 vouched for by `secret`, naming `subject`, over `transport`.
fn preface(secret: &str, subject: Option<&str>, transport: u8) -> Vec<u8> {
    let mut out = SIGNATURE.to_vec();
    out.extend_from_slice(&[0x21, 0x11, 0, 0]);
    out.extend_from_slice(&[198, 51, 100, 4, 0, 0, 0, 0]);
    out.extend_from_slice(&7000u16.to_be_bytes());
    out.extend_from_slice(&[0, 0]);
    let mut tlv = |kind: u8, value: &[u8]| {
        out.push(kind);
        out.extend_from_slice(&u16::try_from(value.len()).expect("short").to_be_bytes());
        out.extend_from_slice(value);
    };
    tlv(0xE0, secret.as_bytes());
    if let Some(subject) = subject {
        tlv(0xE1, subject.as_bytes());
    }
    tlv(0xE2, &[transport]);
    let len = u16::try_from(out.len() - 16).expect("short");
    out[14..16].copy_from_slice(&len.to_be_bytes());
    out
}

/// How a test connection reaches the node.
#[derive(Clone, Copy)]
pub(crate) enum Via<'a> {
    /// Straight to the listener, with no preface.
    Plain,
    /// Through the edge over h2, with this certificate name, if any.
    Edge(Option<&'a str>),
    /// Through the edge as a gRPC call.
    Grpc,
}

/// Sends `GET target` with `headers` and answers the status and body.
pub(crate) fn send(r: &Rig, via: Via<'_>, target: &str, headers: &[(&str, &str)]) -> (u16, String) {
    // Each request lands in its own throttle window.
    r.now.fetch_add(11_000, Ordering::SeqCst);
    send_now(r.server.local_addr(), via, target, headers)
}

fn send_now(
    addr: SocketAddr,
    via: Via<'_>,
    target: &str,
    headers: &[(&str, &str)],
) -> (u16, String) {
    sent(addr, via, "GET", target, headers, "")
}

/// Sends `method target` with `headers` and `body`; answers the status and body.
fn sent(
    addr: SocketAddr,
    via: Via<'_>,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).expect("connects");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("timeout");
    let mut out = match via {
        Via::Plain => Vec::new(),
        Via::Edge(subject) => preface(EDGE, subject, 2),
        Via::Grpc => preface(EDGE, None, 4),
    };
    out.extend_from_slice(
        format!(
            "{method} {target} HTTP/1.1\r\nhost: n\r\nconnection: close\r\ncontent-length: {}\r\n",
            body.len()
        )
        .as_bytes(),
    );
    for (name, value) in headers {
        out.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
    }
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(body.as_bytes());
    stream.write_all(&out).expect("writes");
    let mut reply = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                reply.extend_from_slice(&chunk[..n]);
                assert!(reply.len() < 1 << 20, "a bounded answer");
            }
        }
    }
    let text = String::from_utf8_lossy(&reply).into_owned();
    let status = text
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let body = text
        .split_once("\r\n\r\n")
        .map_or("", |(_, b)| b)
        .to_owned();
    (status, body)
}

pub(crate) fn json(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {body}"))
}

fn front(attr_prefix: Option<&str>, anonymous: bool) -> FrontSettings {
    FrontSettings {
        proxy: Some(proxy(attr_prefix)),
        anonymous,
    }
}

pub(crate) fn basic(credentials: &str) -> String {
    format!("Basic {}", crate::support::base64(credentials.as_bytes()))
}

// AC-18
#[test]
fn a_listed_proxy_names_the_user_roles_attributes_and_client_address() {
    let r = rig(&front(Some("x-proxy-ext-"), false));
    let (status, body) = send(
        &r,
        Via::Edge(Some("nginx")),
        AUTHINFO,
        &[
            ("x-proxy-user", "alice"),
            ("x-proxy-roles", " analysts , ,ops"),
            ("x-proxy-ext-dept", "eng"),
            ("x-forwarded-for", "10.0.0.1, 203.0.113.9"),
            ("x-forwarded-for", "192.0.2.7:4431"),
        ],
    );
    assert_eq!(status, 200, "{body}");
    let v = json(&body);
    assert_eq!(v["user_name"], "alice");
    assert_eq!(v["backend_roles"], serde_json::json!(["analysts", "ops"]));
    assert_eq!(
        v["custom_attribute_names"],
        serde_json::json!(["attr.proxy.dept", "attr.proxy.username"])
    );
    assert_eq!(v["remote_address"], "192.0.2.7:4431", "the rightmost entry");
    // Without X-Forwarded-For the address is the connection's; an entry that does not
    // parse gives none, never the proxy's own.
    let alone = |xff: Option<&str>| {
        let mut headers = vec![("x-proxy-user", "alice")];
        headers.extend(xff.map(|x| ("x-forwarded-for", x)));
        json(&send(&r, Via::Edge(Some("nginx")), AUTHINFO, &headers).1)["remote_address"].clone()
    };
    assert_eq!(alone(None), "198.51.100.4:7000");
    assert_eq!(alone(Some("10.0.0.1, unknown")), Value::Null);
    assert_eq!(alone(Some("2001:db8::5")), "[2001:db8::5]:0");
}

// AC-18
#[test]
fn a_listed_proxy_without_a_user_header_falls_through_and_is_never_its_own_identity() {
    let r = rig(&front(None, false));
    let none = send(&r, Via::Edge(Some("nginx")), AUTHINFO, &[]);
    assert_eq!(none.0, 401, "the proxy's own name is no identity");
    let admin = send(
        &r,
        Via::Edge(Some("nginx")),
        AUTHINFO,
        &[("authorization", &basic(ADMIN))],
    );
    assert_eq!(admin.0, 200, "{admin:?}");
    assert_eq!(json(&admin.1)["user_name"], "admin");
    // An unlisted certificate name is a certificate identity, and its proxy headers are
    // dropped unread.
    let cert = send(
        &r,
        Via::Edge(Some("someone")),
        AUTHINFO,
        &[("x-proxy-user", "alice")],
    );
    assert_eq!(cert.0, 200, "{cert:?}");
    assert_eq!(json(&cert.1)["user_name"], "cert:someone");
}

// AC-19
#[test]
fn the_proxy_secret_proves_a_proxy_only_over_the_edge_and_once() {
    let r = rig(&front(None, false));
    let with = |via: Via<'_>, secrets: &[&str]| {
        let mut headers = vec![("x-proxy-user", "bob")];
        headers.extend(secrets.iter().map(|s| ("x-oss-proxy-secret", *s)));
        send(&r, via, AUTHINFO, &headers)
    };
    let ok = with(Via::Edge(None), &[PROXY_SECRET]);
    assert_eq!(ok.0, 200, "{ok:?}");
    assert_eq!(json(&ok.1)["user_name"], "bob");
    assert_eq!(with(Via::Edge(None), &["wrong"]).0, 401);
    assert_eq!(with(Via::Plain, &[PROXY_SECRET]).0, 401, "not vouched for");
    assert_eq!(
        with(Via::Edge(None), &[PROXY_SECRET, PROXY_SECRET]).0,
        401,
        "repeated"
    );
}

// AC-19
#[test]
fn wrong_proxy_secrets_are_throttled_before_any_comparison() {
    let r = rig(&front(None, false));
    let addr = r.server.local_addr();
    let wrong = || {
        send_now(
            addr,
            Via::Edge(None),
            AUTHINFO,
            &[("x-oss-proxy-secret", "x")],
        )
    };
    for _ in 0..5 {
        assert_eq!(wrong().0, 401);
    }
    assert_eq!(wrong().0, 429);
    let right = send_now(
        addr,
        Via::Edge(None),
        AUTHINFO,
        &[
            ("x-oss-proxy-secret", PROXY_SECRET),
            ("x-proxy-user", "bob"),
        ],
    );
    assert_eq!(right.0, 429, "the right secret waits out the window too");
    r.now.fetch_add(11_000, Ordering::SeqCst);
    let after = send_now(
        addr,
        Via::Edge(None),
        AUTHINFO,
        &[
            ("x-oss-proxy-secret", PROXY_SECRET),
            ("x-proxy-user", "bob"),
        ],
    );
    assert_eq!(after.0, 200, "{after:?}");
}

// AC-20
#[test]
fn no_handler_sees_the_proxy_headers_from_anyone() {
    let r = rig(&front(Some("x-proxy-ext-"), false));
    let headers = [
        ("authorization", basic(ADMIN)),
        ("x-proxy-user", "alice".to_owned()),
        ("x-proxy-roles", "all".to_owned()),
        ("x-proxy-ext-dept", "eng".to_owned()),
        ("x-oss-proxy-secret", PROXY_SECRET.to_owned()),
        ("x-forwarded-for", "192.0.2.7".to_owned()),
    ];
    let headers: Vec<(&str, &str)> = headers.iter().map(|(n, v)| (*n, v.as_str())).collect();
    // The secret is sent only where it is right: elsewhere it refuses the request.
    for (via, upto) in [
        (Via::Plain, 4),
        (Via::Edge(Some("someone")), 4),
        (Via::Edge(Some("nginx")), 5),
        (Via::Edge(None), 5),
    ] {
        let mut sent = headers[..upto].to_vec();
        sent.push(headers[5]);
        let (status, body) = send(&r, via, "/echo", &sent);
        assert_eq!(status, 200, "{body}");
        assert_eq!(
            json(&body),
            serde_json::json!([
                "x-proxy-user=-",
                "x-proxy-roles=-",
                "x-proxy-ext-dept=-",
                "x-oss-proxy-secret=-",
                "x-forwarded-for=192.0.2.7"
            ])
        );
    }
    // A client sending a proxy's headers stays who its credentials say.
    let plain = send(&r, Via::Plain, AUTHINFO, &headers[..3]);
    assert_eq!(json(&plain.1)["user_name"], "admin");
}

// AC-21
#[test]
fn a_proxy_cannot_claim_a_stored_reserved_repeated_or_oversized_user() {
    let r = rig(&front(Some("x-proxy-ext-"), false));
    let put = sent(
        r.server.local_addr(),
        Via::Plain,
        "PUT",
        &format!("{API}/internalusers/carol"),
        &[
            ("authorization", &basic(ADMIN)),
            ("content-type", "application/json"),
        ],
        r#"{"password":"Zz9!longEnough"}"#,
    );
    assert!(put.0 == 200 || put.0 == 201, "{put:?}");
    let as_proxy =
        |headers: &[(&str, &str)]| send(&r, Via::Edge(Some("nginx")), AUTHINFO, headers).0;
    assert_eq!(
        as_proxy(&[("x-proxy-user", "admin")]),
        401,
        "the administrator"
    );
    assert_eq!(as_proxy(&[("x-proxy-user", "carol")]), 401, "a stored user");
    assert_eq!(as_proxy(&[("x-proxy-user", "cert:nginx")]), 401);
    assert_eq!(as_proxy(&[("x-proxy-user", "plugin:x")]), 401);
    assert_eq!(
        as_proxy(&[("x-proxy-user", "a"), ("x-proxy-user", "b")]),
        401
    );
    assert_eq!(as_proxy(&[("x-proxy-user", &"u".repeat(257))]), 401);
    let roles = vec!["r"; 65].join(",");
    assert_eq!(
        as_proxy(&[("x-proxy-user", "u"), ("x-proxy-roles", &roles)]),
        401
    );
    assert_eq!(
        as_proxy(&[
            ("x-proxy-user", "u"),
            ("x-proxy-roles", "a"),
            ("x-proxy-roles", "b")
        ]),
        401
    );
    let attrs: Vec<(String, String)> = (0..33)
        .map(|i| (format!("x-proxy-ext-a{i}"), "v".to_owned()))
        .collect();
    let mut many = vec![("x-proxy-user", "u")];
    many.extend(attrs.iter().map(|(n, v)| (n.as_str(), v.as_str())));
    assert_eq!(as_proxy(&many), 401, "past the attribute limit");
    // A refused claim stops the chain: valid credentials beside it do not let it in.
    let admin = basic(ADMIN);
    assert_eq!(
        as_proxy(&[("x-proxy-user", "admin"), ("authorization", &admin)]),
        401
    );
    assert_eq!(
        as_proxy(&[("x-proxy-user", "u"), ("x-proxy-roles", "a,b")]),
        200
    );
}
