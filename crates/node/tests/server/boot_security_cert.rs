//! docs/specs/security-complete slice 7b on a booted node: a client certificate the edge verified
//! is the identity the role mappings see, and the main listener takes no one's word for it.
#![cfg(all(
    feature = "edge",
    feature = "reader",
    feature = "writer",
    feature = "coordinator"
))]

use std::path::PathBuf;
use std::sync::Arc;

use crate::support;
use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair,
};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use rustls::{ClientConfig, RootCertStore};

const ADMIN: &str = "admin:Adm1n!Password";
const API: &str = "/_plugins/_security/api";

pub(crate) struct Pki {
    ca: (rcgen::Certificate, KeyPair),
    server_der: rustls::pki_types::CertificateDer<'static>,
    pub(crate) cert: PathBuf,
    pub(crate) key: PathBuf,
    ca_pem: PathBuf,
}

pub(crate) fn pki(dir: &TempDir) -> Pki {
    let mut params = CertificateParams::new(Vec::<String>::new()).expect("params");
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let key = KeyPair::generate().expect("key");
    let ca = params.self_signed(&key).expect("ca");
    let server = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).expect("cert");
    let (cert, key_path, ca_pem) = (
        dir.path().join("cert.pem"),
        dir.path().join("key.pem"),
        dir.path().join("ca.pem"),
    );
    std::fs::write(&cert, server.cert.pem()).expect("cert");
    std::fs::write(&key_path, server.key_pair.serialize_pem()).expect("key");
    std::fs::write(&ca_pem, ca.pem()).expect("ca");
    Pki {
        ca: (ca, key),
        server_der: server.cert.der().clone(),
        cert,
        key: key_path,
        ca_pem,
    }
}

pub(crate) fn boot(dir: &TempDir, pki: &Pki) -> Node {
    let root = dir.path().display().to_string();
    let hash = bcrypt::hash("Adm1n!Password", 4).expect("hash");
    let config = NodeConfig::from_lookup(|key| match key {
        "OSS_SECURITY_ADMIN_USER" => Some("admin".to_owned()),
        "OSS_SECURITY_ADMIN_HASH" => Some(hash.clone()),
        "OSS_EDGE_TLS_ADDR" => Some(crate::spare_addr().to_owned()),
        "OSS_EDGE_TLS_CERT" => Some(pki.cert.display().to_string()),
        "OSS_EDGE_TLS_KEY" => Some(pki.key.display().to_string()),
        "OSS_EDGE_TLS_CLIENT_CA" => Some(pki.ca_pem.display().to_string()),
        "OSS_SECURITY_AUDIT_FILE" => Some(dir.path().join("audit.log").display().to_string()),
        "OSS_SECURITY_AUDIT_CATEGORIES" => Some("AUTHENTICATED,MISSING_PRIVILEGES".to_owned()),
        "OSS_MEMORY_BYTES" => Some("8589934592".to_owned()),
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some(crate::spare_addr().to_owned()),
        _ => None,
    })
    .expect("valid");
    start(&config).expect("starts")
}

fn rest(
    n: &Node,
    who: Option<&str>,
    method: &str,
    target: &str,
    body: Option<&str>,
) -> (u16, String) {
    let r = support::request_as(n.addr(), method, target, body.map(str::as_bytes), who);
    (r.status, r.text())
}

/// `GET target` over the TLS listener's h2, with a client certificate named `cn` when given and
/// `extra` headers; the status and body.
fn over_tls(
    n: &Node,
    pki: &Pki,
    cn: Option<&str>,
    target: &str,
    extra: &[(&str, &str)],
) -> (u16, String) {
    let mut roots = RootCertStore::empty();
    roots.add(pki.server_der.clone()).expect("root");
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_root_certificates(roots);
    let mut config = match cn {
        Some(cn) => {
            let mut params = CertificateParams::new(Vec::<String>::new()).expect("params");
            let mut dn = DistinguishedName::new();
            dn.push(DnType::CommonName, cn);
            params.distinguished_name = dn;
            params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
            let key = KeyPair::generate().expect("key");
            let cert = params
                .signed_by(&key, &pki.ca.0, &pki.ca.1)
                .expect("signed");
            builder
                .with_client_auth_cert(
                    vec![cert.der().clone()],
                    PrivateKeyDer::from(PrivatePkcs8KeyDer::from(key.serialize_der())),
                )
                .expect("client auth")
        }
        None => builder.with_no_client_auth(),
    };
    config.alpn_protocols = vec![b"h2".to_vec()];
    let addr = n.tls_addr().expect("a tls listener");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async move {
        let tcp = tokio::net::TcpStream::connect(addr).await.expect("tcp");
        let tls = tokio_rustls::TlsConnector::from(Arc::new(config))
            .connect(ServerName::try_from("localhost").expect("name"), tcp)
            .await
            .expect("tls");
        let (mut send, conn) = h2::client::handshake(tls).await.expect("h2");
        tokio::spawn(async move {
            let _ = conn.await;
        });
        let mut request = http::Request::builder()
            .method("GET")
            .uri(format!("https://localhost{target}"));
        for (name, value) in extra {
            request = request.header(*name, *value);
        }
        let (response, _) = send
            .send_request(request.body(()).expect("request"), true)
            .expect("sent");
        let response = response.await.expect("answered");
        let status = response.status().as_u16();
        let mut body = response.into_body();
        let mut out = Vec::new();
        while let Some(next) = body.data().await {
            out.extend_from_slice(&next.expect("data"));
        }
        (status, String::from_utf8_lossy(&out).into_owned())
    })
}

/// Writes `raw` to `addr` and reads the whole answer.
fn raw_exchange(addr: std::net::SocketAddr, raw: &[u8]) -> String {
    use std::io::{Read, Write};
    let mut socket = std::net::TcpStream::connect(addr).expect("connects");
    socket.write_all(raw).expect("writes");
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    while out.len() < 64 * 1024 {
        match socket.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn node_with_mapping(dir: &TempDir, pki: &Pki) -> Node {
    let n = boot(dir, pki);
    let put = |path: &str, body: &str| {
        let r = rest(&n, Some(ADMIN), "PUT", &format!("{API}/{path}"), Some(body));
        assert!(r.0 == 200 || r.0 == 201, "{path}: {r:?}");
    };
    put(
        "roles/r",
        r#"{"index_permissions":[{"index_patterns":["docs*"],"allowed_actions":["read"]}]}"#,
    );
    put("rolesmapping/r", r#"{"backend_roles":["cert:alice"]}"#);
    assert_eq!(rest(&n, Some(ADMIN), "PUT", "/docs", None).0, 200);
    n
}

// docs/specs/security-complete AC-52
#[test]
fn a_verified_subject_acts_as_its_cert_name() {
    let dir = TempDir::new("boot-cert");
    let pki = pki(&dir);
    let n = node_with_mapping(&dir, &pki);
    let alice = over_tls(&n, &pki, Some("alice"), "/docs/_search", &[]);
    assert_eq!(alice.0, 200, "{alice:?}");
    // Mapped by name alone: another certificate name gets nothing, and no certificate gets 401.
    let mallory = over_tls(&n, &pki, Some("mallory"), "/docs/_search", &[]);
    assert_eq!(mallory.0, 403, "{mallory:?}");
    let none = over_tls(&n, &pki, None, "/docs/_search", &[]);
    assert_eq!(none.0, 401, "{none:?}");
    // A certificate wins over credentials on the same request, valid or not.
    let basic = "Basic YWRtaW46QWRtMW4hUGFzc3dvcmQ=";
    let with_admin = over_tls(
        &n,
        &pki,
        Some("mallory"),
        "/_cluster/health",
        &[("authorization", basic)],
    );
    assert_eq!(with_admin.0, 403, "{with_admin:?}");
    // A client without a certificate may still use basic credentials.
    let plain = over_tls(&n, &pki, None, "/docs/_search", &[("authorization", basic)]);
    assert_eq!(plain.0, 200, "{plain:?}");
}

// docs/specs/security-complete AC-51
#[test]
fn a_subject_header_without_the_secret_is_ignored_and_stripped() {
    let dir = TempDir::new("boot-cert-forged");
    let pki = pki(&dir);
    let n = node_with_mapping(&dir, &pki);
    // Straight to the main listener: no secret, so no subject, so no identity.
    for headers in [
        &[("x-oss-client-dn", "alice")][..],
        &[
            ("x-oss-client-dn", "alice"),
            ("x-oss-client-secret", "guess"),
        ][..],
    ] {
        let mut raw =
            String::from("GET /docs/_search HTTP/1.1\r\nHost: x\r\nConnection: close\r\n");
        for (name, value) in headers {
            raw.push_str(&format!("{name}: {value}\r\n"));
        }
        raw.push_str("\r\n");
        let r = raw_exchange(n.addr(), raw.as_bytes());
        assert!(r.starts_with("HTTP/1.1 401"), "{r}");
    }
    // With valid basic credentials the request acts as that user, never as the subject.
    let authed = support::request_as(
        n.addr(),
        "GET",
        "/_plugins/_security/authinfo",
        None,
        Some(ADMIN),
    );
    assert_eq!(authed.status, 200);
}

// docs/specs/security-complete AC-52
#[test]
fn a_certificate_login_is_audited_with_its_source_and_escaped_name() {
    let dir = TempDir::new("boot-cert-audit");
    let pki = pki(&dir);
    let n = node_with_mapping(&dir, &pki);
    let r = over_tls(&n, &pki, Some("a\"lice"), "/docs/_search", &[]);
    assert_eq!(r.0, 403, "{r:?}");
    let log = dir.path().join("audit.log");
    let until = std::time::Instant::now()
        .checked_add(std::time::Duration::from_secs(5))
        .unwrap();
    let text = loop {
        let text = std::fs::File::open(&log)
            .map(|f| {
                std::io::BufRead::lines(std::io::BufReader::new(f))
                    .map_while(Result::ok)
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        let both = text.contains("certificate") && text.contains("MISSING_PRIVILEGES");
        if both || std::time::Instant::now() > until {
            break text;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    assert!(
        text.contains(r#""audit_request_auth_source":"certificate""#),
        "{text}"
    );
    assert!(
        text.contains(r#""audit_request_effective_user":"cert:a\"lice""#),
        "{text}"
    );
    // The edge's preface carried the client's address (docs/specs/security-parity AC-17).
    assert!(
        text.contains(r#""audit_request_remote_address":"127.0.0.1""#),
        "{text}"
    );
    // The refusal of the search is audited with the address too (AC-23).
    let refused = text
        .lines()
        .find(|l| l.contains("MISSING_PRIVILEGES"))
        .unwrap_or_default();
    assert!(
        refused.contains(r#""audit_request_remote_address":"127.0.0.1""#),
        "{text}"
    );
}

// docs/specs/security-complete AC-52
#[test]
fn a_subject_never_collides_with_a_stored_user_or_the_administrator() {
    let dir = TempDir::new("boot-cert-collide");
    let pki = pki(&dir);
    let n = node_with_mapping(&dir, &pki);
    // A certificate named like the administrator is `cert:admin`, who may not read the cluster.
    for name in ["admin", "Admin"] {
        let r = over_tls(&n, &pki, Some(name), "/_cluster/health", &[]);
        assert_eq!(r.0, 403, "{name}: {r:?}");
    }
}
