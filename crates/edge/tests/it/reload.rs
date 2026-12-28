#![allow(missing_docs)]
//! Reloading the TLS listeners' certificates from their files (docs/adr/0145): checked first,
//! then replaced on every listener together, or not at all.

use crate::support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use oss_edge::reload::Outcome;
use oss_edge::{Edge, EdgeConfig};
use rcgen::{CertificateParams, KeyPair};
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use support::{State, WORKERS, start};
use tokio_rustls::TlsConnector;

/// A self-signed certificate for `names`, valid from `from` to `to` (years), and its key.
fn made(names: &[&str], from: i32, to: i32) -> (String, String, CertificateDer<'static>) {
    let mut params =
        CertificateParams::new(names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>())
            .expect("params");
    params.not_before = rcgen::date_time_ymd(from, 1, 1);
    params.not_after = rcgen::date_time_ymd(to, 1, 1);
    let key = KeyPair::generate().expect("key");
    let cert = params.self_signed(&key).expect("cert");
    (cert.pem(), key.serialize_pem(), cert.der().clone())
}

struct Files {
    dir: PathBuf,
    cert: PathBuf,
    key: PathBuf,
}

impl Files {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("oss-edge-reload-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        Self {
            cert: dir.join("cert.pem"),
            key: dir.join("key.pem"),
            dir,
        }
    }

    fn write(&self, (cert, key, _): &(String, String, CertificateDer<'static>)) {
        std::fs::write(&self.cert, cert).expect("cert");
        std::fs::write(&self.key, key).expect("key");
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn config(upstream: std::net::SocketAddr, f: &Files) -> EdgeConfig {
    let mut c = EdgeConfig::new(upstream, WORKERS);
    c.tls = Some("127.0.0.1:0".parse().expect("addr"));
    c.cert = Some(f.cert.clone());
    c.key = Some(f.key.clone());
    c
}

/// Whether clients trusting only `root` for `name` complete a handshake with `edge`: over TCP,
/// and over HTTP/3 when that listener is configured (`true` when it is not).
async fn serves(edge: &Edge, root: &CertificateDer<'static>, name: &str) -> (bool, bool) {
    let mut roots = RootCertStore::empty();
    roots.add(root.clone()).expect("root");
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut c = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    c.alpn_protocols = vec![b"h2".to_vec()];
    let tcp = tokio::net::TcpStream::connect(edge.tls_addr().expect("bound"))
        .await
        .expect("tcp");
    let over_tcp = TlsConnector::from(Arc::new(c))
        .connect(ServerName::try_from(name.to_owned()).expect("name"), tcp)
        .await
        .is_ok();
    let Some(h3) = edge.h3_addr() else {
        return (over_tcp, true);
    };
    let client = support::quic::endpoint_for_certificate(root, &[b"h3"]);
    let over_quic = match client.connect(h3, name) {
        Ok(connecting) => matches!(
            tokio::time::timeout(Duration::from_secs(5), connecting).await,
            Ok(Ok(_))
        ),
        Err(_) => false,
    };
    client.close(0u32.into(), b"");
    (over_tcp, over_quic)
}

fn reload(edge: &Edge, same_names: bool) -> Result<Outcome, String> {
    edge.reloader().expect("a TLS listener").reload(same_names)
}

fn serial(edge: &Edge) -> String {
    edge.certificates().expect("listed")[0]
        .serial_number
        .clone()
}

// docs/specs/security-parity AC-66
#[tokio::test(flavor = "multi_thread")]
async fn a_new_chain_with_the_same_names_is_served_by_the_next_handshake() {
    let state = Arc::new(State::default());
    let (server, budget, upstream) = start(&state);
    let f = Files::new("swap");
    let first = made(&["localhost"], 2020, 2090);
    f.write(&first);
    let mut c = config(upstream, &f);
    c.h3 = Some("127.0.0.1:0".parse().expect("addr"));
    let edge = Edge::start(c, &budget).expect("starts");
    assert_eq!(serves(&edge, &first.2, "localhost").await, (true, true));
    assert_eq!(
        reload(&edge, true),
        Ok(Outcome::Unchanged),
        "the same files"
    );
    let before = serial(&edge);
    let second = made(&["localhost"], 2020, 2090);
    f.write(&second);
    let Ok(Outcome::Updated { old, new }) = reload(&edge, true) else {
        panic!("a new chain with the same names is served");
    };
    assert_eq!(old[0].serial_number, before);
    assert_eq!(new[0].serial_number, serial(&edge));
    assert_ne!(before, serial(&edge));
    assert_eq!(
        serves(&edge, &second.2, "localhost").await,
        (true, true),
        "the next handshake on either listener has the new chain"
    );
    assert_eq!(
        serves(&edge, &first.2, "localhost").await,
        (false, false),
        "and never the old one"
    );
    edge.shutdown();
    server.shutdown();
}

// docs/specs/security-parity AC-66
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_reload_keeps_what_every_listener_served() {
    let state = Arc::new(State::default());
    let (server, budget, upstream) = start(&state);
    let f = Files::new("refuse");
    let first = made(&["localhost"], 2020, 2090);
    f.write(&first);
    let mut c = config(upstream, &f);
    c.h3 = Some("127.0.0.1:0".parse().expect("addr"));
    let edge = Edge::start(c, &budget).expect("starts");
    let mut served = (first.2.clone(), "localhost");
    let other = made(&["other.example"], 2020, 2090);
    f.write(&other);
    let names = refused(&edge, true, &served).await;
    assert!(names.contains("differ"), "{names}");
    assert!(
        matches!(reload(&edge, false), Ok(Outcome::Updated { .. })),
        "without the name check the same files are taken"
    );
    served = (other.2.clone(), "other.example");
    assert_eq!(serves(&edge, &served.0, served.1).await, (true, true));
    f.write(&made(&["other.example"], 2000, 2001));
    let expired = refused(&edge, false, &served).await;
    assert!(expired.contains("not valid now"), "{expired}");
    let (cert, _, _) = made(&["other.example"], 2020, 2090);
    let (_, key, _) = made(&["other.example"], 2020, 2090);
    std::fs::write(&f.cert, cert).expect("cert");
    std::fs::write(&f.key, key).expect("key");
    let mismatched = refused(&edge, false, &served).await;
    assert!(mismatched.contains("do not match"), "{mismatched}");
    std::fs::write(&f.cert, vec![b'-'; (1 << 20) + 1]).expect("big");
    let big = refused(&edge, false, &served).await;
    assert!(big.contains("larger than"), "{big}");
    f.write(&made(&["other.example"], 2020, 2090));
    remove(&f.key);
    let missing = refused(&edge, false, &served).await;
    assert!(missing.contains("edge key"), "{missing}");
    edge.shutdown();
    server.shutdown();
}

/// Asserts a reload is refused and both listeners still serve `served`; returns why.
async fn refused(
    edge: &Edge,
    same_names: bool,
    served: &(CertificateDer<'static>, &str),
) -> String {
    let before = serial(edge);
    let refused = reload(edge, same_names);
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(serial(edge), before, "nothing replaced in the view");
    assert_eq!(
        serves(edge, &served.0, served.1).await,
        (true, true),
        "both listeners keep the old chain"
    );
    refused.err().unwrap_or_default()
}

// docs/specs/security-parity AC-66
#[tokio::test(flavor = "multi_thread")]
async fn a_client_ca_rotation_alone_keeps_the_key_material_unchecked() {
    let state = Arc::new(State::default());
    let (server, budget, upstream) = start(&state);
    let f = Files::new("ca");
    let leaf = made(&["localhost"], 2000, 2001);
    f.write(&leaf);
    let ca = f.dir.join("ca.pem");
    std::fs::write(&ca, made(&["ca-one"], 2020, 2090).0).expect("ca");
    let mut c = config(upstream, &f);
    c.client_ca = Some(ca.clone());
    c.trusted_secret = Some(oss_edge::Secret::new("reload-test-secret"));
    let edge = Edge::start(c, &budget).expect("starts");
    let before = edge.certificates().expect("listed");
    let next = made(&["ca-two"], 2020, 2090);
    std::fs::write(&ca, &next.0).expect("ca");
    let Ok(Outcome::Updated { new, .. }) = reload(&edge, true) else {
        panic!("a new client CA is taken although the unchanged leaf has expired");
    };
    assert_ne!(
        new[0].serial_number, before[0].serial_number,
        "the CA comes first"
    );
    assert_eq!(
        new[1].serial_number, before[1].serial_number,
        "the leaf stays"
    );
    edge.shutdown();
    server.shutdown();
}

fn remove(path: &Path) {
    std::fs::remove_file(path).expect("removed");
}
