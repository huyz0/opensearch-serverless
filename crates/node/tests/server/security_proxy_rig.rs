//! The rig of the slice 3b server tests (docs/specs/security-parity): a node with the trusted-proxy domain (`proxy`, `extended-proxy`)
//! proven by a listed certificate name or the proxy secret over an edge-vouched connection,
//! the headers it reads taken out of every request, and anonymous login (ADR 0140).

// ARITH: small fixed sizes in a test; no overflow.
#![allow(clippy::arithmetic_side_effects)]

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
use oss_node::security_setting::{FrontSettings, JwtSettings, ProxySettings, SecretDigest};
use oss_node::security_state::{Clock, SecurityState};
use oss_rest::{JSON, Method, Request, Response, Router, Server, TrustedSecret};
use serde_json::Value;

pub(crate) const BUF: usize = 1 << 16;
pub(crate) const EDGE: &str = "the-edge-process-secret";
pub(crate) const PROXY_SECRET: &str = "0123456789abcdef0123456789abcdef-proxy";
pub(crate) const SIGNATURE: [u8; 12] = *b"\r\n\r\n\0\r\nQUIT\n";
pub(crate) const AUTHINFO: &str = "/_plugins/_security/authinfo";

pub(crate) struct Rig {
    pub(crate) server: Server,
    pub(crate) now: Arc<AtomicU64>,
}

pub(crate) fn digest(secret: &str) -> SecretDigest {
    let d = ring::digest::digest(&ring::digest::SHA256, secret.as_bytes());
    let mut bytes = [0u8; 32];
    bytes.copy_from_slice(d.as_ref());
    SecretDigest(bytes)
}

pub(crate) fn proxy(attr_prefix: Option<&str>) -> ProxySettings {
    ProxySettings {
        subjects: vec![Box::from("nginx")],
        subjects_dn: false,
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
    rig_audited(front, None)
}

/// [`rig`] auditing logins and failed logins to `file`, when given.
pub(crate) fn rig_audited(front: &FrontSettings, file: Option<&str>) -> Rig {
    rig_full(front, file, None)
}

/// [`rig`] with the token domain `jwt` and `/echo` also taking parameter `q`.
pub(crate) fn rig_jwt(front: &FrontSettings, jwt: &JwtSettings) -> Rig {
    rig_full(front, None, Some(jwt))
}

fn rig_full(front: &FrontSettings, file: Option<&str>, jwt: Option<&JwtSettings>) -> Rig {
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
        .with_domain(jwt)
        .with_front(front, Arc::clone(&clock));
    let echo = |req: &mut Request<'_>, resp: &mut Response<'_>| {
        let seen: Vec<String> = [
            "x-proxy-user",
            "x-proxy-roles",
            "x-proxy-ext-dept",
            "x-oss-proxy-secret",
            "x-forwarded-for",
            "x-auth-token",
        ]
        .iter()
        .map(|h| format!("{h}={}", req.header(h).unwrap_or("-")))
        .chain([format!("query={}", req.raw_query())])
        .collect();
        resp.send(
            200,
            JSON,
            serde_json::to_string(&seen).expect("json").as_bytes(),
        )
    };
    let router = oss_node::security_route::all(
        Router::new(),
        &service,
        &state,
        &std::sync::Arc::new(oss_node::security_certs::Certificates::new("n1", "c")),
    )
    .expect("routes");
    let router = router
        .route(Method::Get, "/echo", &["q"], echo)
        .expect("route");
    let router = oss_node::security_proxy::proxy_headers(router, &auth);
    let router = router
        .with_guard(Arc::new(AuthGuard(Arc::new(auth), audit(file))))
        .with_trusted_subject(TrustedSecret::new(EDGE));
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    Rig { server, now }
}

pub(crate) fn audit(file: Option<&str>) -> Option<Arc<oss_node::security_audit::Audit>> {
    let file = file?;
    let settings = oss_node::security_setting::read_audit(&|key: &str| match key {
        "OSS_SECURITY_AUDIT_FILE" => Some(file.to_owned()),
        "OSS_SECURITY_AUDIT_CATEGORIES" => Some("AUTHENTICATED,FAILED_LOGIN".to_owned()),
        _ => None,
    })
    .expect("audit settings");
    Some(oss_node::security_audit::Audit::for_node(settings).expect("audit"))
}

/// The audit lines written to `file` once one holds `needle`, waiting up to 5 s.
pub(crate) fn audited(file: &std::path::Path, needle: &str) -> String {
    let until = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let text = std::fs::File::open(file)
            .map(|f| {
                std::io::BufRead::lines(std::io::BufReader::new(f))
                    .map_while(Result::ok)
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        if text.contains(needle) || std::time::Instant::now() > until {
            return text;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A preface for 198.51.100.4:7000 vouched for by `secret`, naming `subject`, over `transport`.
pub(crate) fn preface(secret: &str, subject: Option<&str>, transport: u8) -> Vec<u8> {
    preface_of(secret, subject.map(|s| (0xE1, s)), transport)
}

/// [`preface`] with the subject in field `kind`: 0xE1 an attribute value, 0xE3 a whole DN.
pub(crate) fn preface_of(secret: &str, subject: Option<(u8, &str)>, transport: u8) -> Vec<u8> {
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
    if let Some((kind, subject)) = subject {
        tlv(kind, subject.as_bytes());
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
    /// Through the edge over h2, with this whole certificate DN.
    EdgeDn(&'a str),
}

/// Sends `GET target` with `headers` and answers the status and body.
pub(crate) fn send(r: &Rig, via: Via<'_>, target: &str, headers: &[(&str, &str)]) -> (u16, String) {
    // Each request lands in its own throttle window.
    r.now.fetch_add(11_000, Ordering::SeqCst);
    send_now(r.server.local_addr(), via, target, headers)
}

pub(crate) fn send_now(
    addr: SocketAddr,
    via: Via<'_>,
    target: &str,
    headers: &[(&str, &str)],
) -> (u16, String) {
    sent(addr, via, "GET", target, headers, "")
}

/// Sends `method target` as `authorization` with a JSON `body` straight to the listener.
pub(crate) fn sent_as(
    r: &Rig,
    method: &str,
    target: &str,
    authorization: &str,
    body: &str,
) -> (u16, String) {
    sent(
        r.server.local_addr(),
        Via::Plain,
        method,
        target,
        &[
            ("authorization", authorization),
            ("content-type", "application/json"),
        ],
        body,
    )
}

/// Sends `method target` with `headers` and `body`; answers the status and body.
pub(crate) fn sent(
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
        Via::EdgeDn(dn) => preface_of(EDGE, Some((0xE3, dn)), 2),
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

pub(crate) fn front(attr_prefix: Option<&str>, anonymous: bool) -> FrontSettings {
    FrontSettings {
        proxy: Some(proxy(attr_prefix)),
        anonymous,
        ..FrontSettings::default()
    }
}

pub(crate) fn basic(credentials: &str) -> String {
    format!("Basic {}", crate::support::base64(credentials.as_bytes()))
}
