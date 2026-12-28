#![allow(missing_docs)]
//! docs/specs/security-complete slice 7b: a verified client certificate's name reaches the server
//! in the one header only the edge sets, and nothing a client sends can stand in for it.

use crate::support;

use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;

use oss_edge::{Edge, EdgeConfig, Secret};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_rest::{
    Admission, Guard, Identity, JSON, Method, Request, Response, Router, Server, ServerConfig,
    TrustedSecret, Verdict,
};
use rcgen::{
    BasicConstraints, Certificate, CertificateParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, IsCa, KeyPair,
};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use support::WORKERS;
use tokio_rustls::TlsConnector;

const SECRET: &str = "per-process-secret-for-the-tests";

struct Guarded;

impl Guard for Guarded {
    fn admit(&self, req: &Admission<'_>) -> Verdict {
        // The name shows what the edge vouched for: subject, address and transport.
        let name = match (req.remote_address(), req.transport()) {
            (Some(addr), Some(t)) => {
                let dn = if req.subject_is_dn() { "dn:" } else { "" };
                format!("{dn}{}@{}/{t:?}", req.subject().unwrap_or("-"), addr.ip())
            }
            _ => req.subject().unwrap_or("-").to_owned(),
        };
        Verdict::Allow(Some(Identity::stored(name.into())))
    }
}

fn server() -> (Server, MemoryBudget, std::net::SocketAddr) {
    let bytes = 64 << 20;
    let budget = MemoryBudget::new(
        &BudgetConfig::new(bytes)
            .with_pool(Pool::RequestBodies, bytes)
            .expect("fits"),
    );
    let router = Router::new()
        .route(
            Method::Get,
            "/who",
            &[],
            |req: &mut Request<'_>, resp: &mut Response<'_>| {
                let seen = req.header("x-oss-client-dn").is_some()
                    || req.header("x-oss-client-secret").is_some()
                    || req.header("x-oss-client-addr").is_some();
                let body = format!(
                    "{{\"who\":\"{}\",\"headers_visible\":{seen}}}",
                    req.principal().unwrap_or("?")
                );
                resp.send(200, JSON, body.as_bytes())
            },
        )
        .expect("route")
        .with_guard(Arc::new(Guarded))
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

struct Authority {
    cert: Certificate,
    key: KeyPair,
}

fn authority(name: &str) -> Authority {
    let mut params = CertificateParams::new(Vec::<String>::new()).expect("params");
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, name);
    params.distinguished_name = dn;
    let key = KeyPair::generate().expect("key");
    let cert = params.self_signed(&key).expect("ca");
    Authority { cert, key }
}

/// A client certificate with these subject names, signed by `ca`.
fn client(ca: &Authority, names: &[&str]) -> (rustls::pki_types::CertificateDer<'static>, KeyPair) {
    let mut params = CertificateParams::new(Vec::<String>::new()).expect("params");
    let mut dn = DistinguishedName::new();
    for (i, name) in names.iter().enumerate() {
        // A second name under the same object identifier is a second attribute, not a replacement.
        let kind = if i == 0 {
            DnType::CommonName
        } else {
            DnType::CustomDnType(vec![2, 5, 4, 3])
        };
        dn.push(kind, *name);
    }
    params.distinguished_name = dn;
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    let key = KeyPair::generate().expect("key");
    let cert = params.signed_by(&key, &ca.cert, &ca.key).expect("signed");
    (cert.der().clone(), key)
}

struct Files {
    cert: PathBuf,
    key: PathBuf,
    ca: PathBuf,
    root: rustls::pki_types::CertificateDer<'static>,
}

fn files(tag: &str, ca: &Authority) -> Files {
    let made = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).expect("cert");
    let dir = std::env::temp_dir().join(format!("oss-edge-cc-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let paths = (
        dir.join("cert.pem"),
        dir.join("key.pem"),
        dir.join("ca.pem"),
    );
    std::fs::write(&paths.0, made.cert.pem()).expect("cert");
    std::fs::write(&paths.1, made.key_pair.serialize_pem()).expect("key");
    std::fs::write(&paths.2, ca.cert.pem()).expect("ca");
    Files {
        cert: paths.0,
        key: paths.1,
        ca: paths.2,
        root: made.cert.der().clone(),
    }
}

fn edge_config(upstream: std::net::SocketAddr, f: &Files) -> EdgeConfig {
    let mut c = EdgeConfig::new(upstream, WORKERS);
    c.tls = Some("127.0.0.1:0".parse().expect("addr"));
    c.cert = Some(f.cert.clone());
    c.key = Some(f.key.clone());
    c.client_ca = Some(f.ca.clone());
    c.trusted_secret = Some(Secret::new(SECRET));
    c
}

/// The answer of `GET /who` over h2, sending `extra` headers, with an optional client certificate.
async fn who(
    edge: &Edge,
    f: &Files,
    cert: Option<(&rustls::pki_types::CertificateDer<'static>, &KeyPair)>,
    extra: &[(&str, &str)],
) -> Result<String, String> {
    let mut roots = RootCertStore::empty();
    roots.add(f.root.clone()).expect("root");
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_root_certificates(roots);
    let mut config = match cert {
        Some((der, key)) => builder
            .with_client_auth_cert(
                vec![der.clone()],
                PrivateKeyDer::from(PrivatePkcs8KeyDer::from(key.serialize_der())),
            )
            .expect("client auth"),
        None => builder.with_no_client_auth(),
    };
    config.alpn_protocols = vec![b"h2".to_vec()];
    let tcp = tokio::net::TcpStream::connect(edge.tls_addr().expect("bound"))
        .await
        .map_err(|e| e.to_string())?;
    let tls = TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from("localhost").expect("name"), tcp)
        .await
        .map_err(|e| e.to_string())?;
    let (mut send, conn) = h2::client::handshake(tls)
        .await
        .map_err(|e| e.to_string())?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let mut request = http::Request::builder()
        .method("GET")
        .uri("https://localhost/who");
    for (name, value) in extra {
        request = request.header(*name, *value);
    }
    let (response, _) = send
        .send_request(request.body(()).expect("request"), true)
        .map_err(|e| e.to_string())?;
    let response = response.await.map_err(|e| e.to_string())?;
    let mut body = response.into_body();
    let mut out = Vec::new();
    while let Some(next) = body.data().await {
        let data = next.map_err(|e| e.to_string())?;
        out.extend_from_slice(&data);
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

// docs/specs/security-complete AC-53, AC-51
#[tokio::test(flavor = "multi_thread")]
async fn the_edge_forwards_a_verified_subject_and_drops_a_forged_one() {
    let (server, budget, upstream) = server();
    let ca = authority("test ca");
    let f = files("ok", &ca);
    let edge = Edge::start(edge_config(upstream, &f), &budget).expect("starts");
    let (der, key) = client(&ca, &["alice"]);
    let forged = [
        ("x-oss-client-dn", "admin"),
        ("x-oss-client-secret", SECRET),
    ];
    // A verified client is its own name, whatever headers it sends.
    let got = who(&edge, &f, Some((&der, &key)), &forged)
        .await
        .expect("served");
    assert!(got.contains(r#""who":"alice@127.0.0.1/H2""#), "{got}");
    assert!(got.contains(r#""headers_visible":false"#), "{got}");
    // A client with no certificate connects and gets no subject, even naming the secret.
    let got = who(&edge, &f, None, &forged).await.expect("served");
    assert!(got.contains(r#""who":"-@127.0.0.1/H2""#), "{got}");
    assert!(got.contains(r#""headers_visible":false"#), "{got}");
    edge.shutdown();
    server.shutdown();
}

// docs/specs/security-parity AC-37
#[tokio::test(flavor = "multi_thread")]
async fn in_dn_mode_the_edge_sends_the_whole_subject_as_a_dn() {
    let (server, budget, upstream) = server();
    let ca = authority("test ca");
    let f = files("dn", &ca);
    let mut config = edge_config(upstream, &f);
    config.subject_attribute = "DN".to_owned();
    let edge = Edge::start(config, &budget).expect("starts");
    // Two CNs are refused in attribute mode; a whole DN carries both, last RDN first.
    let (der, key) = client(&ca, &["alice", "a,b"]);
    let got = who(&edge, &f, Some((&der, &key)), &[])
        .await
        .expect("served");
    assert!(
        got.contains(r#""who":"dn:CN=a\,b,CN=alice@127.0.0.1/H2""#),
        "{got}"
    );
    edge.shutdown();
    server.shutdown();
}

/// The answer of `GET /who` over HTTP/1.1 on TLS (no `h2` offered, so the edge passes it through),
/// with a client certificate and a forged address header.
async fn who_over_http1(
    edge: &Edge,
    f: &Files,
    cert: (&rustls::pki_types::CertificateDer<'static>, &KeyPair),
) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut roots = RootCertStore::empty();
    roots.add(f.root.clone()).expect("root");
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_root_certificates(roots)
        .with_client_auth_cert(
            vec![cert.0.clone()],
            PrivateKeyDer::from(PrivatePkcs8KeyDer::from(cert.1.serialize_der())),
        )
        .expect("client auth");
    let tcp = tokio::net::TcpStream::connect(edge.tls_addr().expect("bound"))
        .await
        .expect("connects");
    let mut tls = TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from("localhost").expect("name"), tcp)
        .await
        .expect("handshake");
    tls.write_all(
        b"GET /who HTTP/1.1\r\nHost: localhost\r\nx-oss-client-addr: 10.9.9.9:1\r\nx-oss-client-dn: admin\r\nConnection: close\r\n\r\n",
    )
    .await
    .expect("sends");
    let mut out = Vec::new();
    let _ = tls.read_to_end(&mut out).await;
    String::from_utf8_lossy(&out).into_owned()
}

// docs/specs/security-parity AC-15
#[tokio::test(flavor = "multi_thread")]
async fn passthrough_carries_the_subject_and_address_and_drops_forged_headers() {
    let (server, budget, upstream) = server();
    let ca = authority("test ca");
    let f = files("h1", &ca);
    let edge = Edge::start(edge_config(upstream, &f), &budget).expect("starts");
    let (der, key) = client(&ca, &["carol"]);
    let got = who_over_http1(&edge, &f, (&der, &key)).await;
    assert!(
        got.contains(r#""who":"carol@127.0.0.1/Passthrough""#),
        "{got}"
    );
    assert!(got.contains(r#""headers_visible":false"#), "{got}");
    edge.shutdown();
    server.shutdown();
}

// docs/specs/security-parity AC-15
#[test]
fn a_connection_without_a_preface_has_no_address() {
    let (server, _budget, upstream) = server();
    let mut tcp = std::net::TcpStream::connect(upstream).expect("connects");
    std::io::Write::write_all(
        &mut tcp,
        b"GET /who HTTP/1.1\r\nHost: a\r\nx-oss-client-addr: 10.9.9.9:1\r\nConnection: close\r\n\r\n",
    )
    .expect("sends");
    let mut buf = [0u8; 4096];
    let mut filled = 0;
    while let Ok(n @ 1..) = std::io::Read::read(&mut tcp, &mut buf[filled..]) {
        filled = (filled + n).min(buf.len());
    }
    let out = String::from_utf8_lossy(&buf[..filled]);
    assert!(
        out.contains(r#""who":"-","headers_visible":false"#),
        "{out}"
    );
    server.shutdown();
}

// docs/specs/security-complete AC-53
#[tokio::test(flavor = "multi_thread")]
async fn a_certificate_from_another_ca_fails_the_handshake() {
    let (server, budget, upstream) = server();
    let ca = authority("test ca");
    let other = authority("other ca");
    let f = files("other", &ca);
    let edge = Edge::start(edge_config(upstream, &f), &budget).expect("starts");
    let (der, key) = client(&other, &["mallory"]);
    let got = who(&edge, &f, Some((&der, &key)), &[]).await;
    assert!(got.is_err(), "{got:?}");
    edge.shutdown();
    server.shutdown();
}

// docs/specs/security-complete AC-53
#[tokio::test(flavor = "multi_thread")]
async fn an_unacceptable_subject_sends_no_header() {
    let (server, budget, upstream) = server();
    let ca = authority("test ca");
    let f = files("bad", &ca);
    let edge = Edge::start(edge_config(upstream, &f), &budget).expect("starts");
    for names in [&["bob "][..], &["a", "b"][..], &[""][..]] {
        let (der, key) = client(&ca, names);
        let got = who(&edge, &f, Some((&der, &key)), &[])
            .await
            .expect("served");
        assert!(
            got.contains(r#""who":"-@127.0.0.1/H2""#),
            "{names:?}: {got}"
        );
    }
    edge.shutdown();
    server.shutdown();
}

// docs/specs/security-complete AC-53
#[test]
fn client_ca_needs_its_secret_a_loopback_upstream_and_a_known_attribute() {
    let ca = authority("test ca");
    let f = files("cfg", &ca);
    let loopback: std::net::SocketAddr = "127.0.0.1:9200".parse().expect("addr");
    assert!(edge_config(loopback, &f).validate().is_ok());
    let mut no_secret = edge_config(loopback, &f);
    no_secret.trusted_secret = None;
    assert!(no_secret.validate().is_err());
    let outside = edge_config("10.1.2.3:9200".parse().expect("addr"), &f);
    assert!(outside.validate().is_err());
    let mut odd = edge_config(loopback, &f);
    odd.subject_attribute = "cn".to_owned();
    assert!(odd.validate().is_err());
    let mut whole = edge_config(loopback, &f);
    whole.subject_attribute = "DN".to_owned();
    assert!(whole.validate().is_ok());
    whole.subject_attribute = "dn".to_owned();
    assert!(whole.validate().is_err());
    let mut none = edge_config(loopback, &f);
    none.tls = None;
    assert!(none.validate().is_err());
}
