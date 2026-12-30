//! The trust and the route node's own identity, against a stock cluster
//! stand-in serving HTTPS that asks for a client certificate but takes
//! none, as the security plugin's OPTIONAL client auth does.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair, SanType};
use rustls::pki_types::PrivateKeyDer;
use rustls::pki_types::pem::PemObject;
use rustls::{ServerConfig, ServerConnection, StreamOwned};

use super::Identity;
use crate::assemble::StockIdentityFiles;

const WAIT: Duration = Duration::from_secs(5);

/// A new empty directory of this test's own.
fn scratch() -> PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "oss-stock-identity-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The files of a CA, a client certificate and key it signed, and a basic
/// auth line, in `dir`, and a server configuration for 127.0.0.1 the CA
/// signed.
fn pki(dir: &Path) -> (StockIdentityFiles, Arc<ServerConfig>) {
    let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_key = KeyPair::generate().unwrap();
    let ca_cert = ca.self_signed(&ca_key).unwrap();
    let mut leaf = CertificateParams::new(Vec::<String>::new()).unwrap();
    leaf.subject_alt_names = vec![SanType::IpAddress([127, 0, 0, 1].into())];
    let key = KeyPair::generate().unwrap();
    let leaf = leaf.signed_by(&key, &ca_cert, &ca_key).unwrap();
    let client_key = KeyPair::generate().unwrap();
    let client = CertificateParams::new(vec!["route".to_owned()])
        .unwrap()
        .signed_by(&client_key, &ca_cert, &ca_key)
        .unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    roots.add(ca_cert.der().clone()).unwrap();
    let clients = rustls::server::WebPkiClientVerifier::builder_with_provider(
        Arc::new(roots),
        Arc::clone(&provider),
    )
    .allow_unauthenticated()
    .build()
    .unwrap();
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_client_cert_verifier(clients)
        .with_single_cert(
            vec![leaf.der().clone()],
            PrivateKeyDer::from_pem_slice(key.serialize_pem().as_bytes()).unwrap(),
        )
        .unwrap();
    let file = |name: &str, text: &str| -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        path
    };
    let files = StockIdentityFiles {
        ca: Some(file("ca.pem", &ca_cert.pem())),
        cert_and_key: Some((
            file("route.pem", &client.pem()),
            file("route.key", &client_key.serialize_pem()),
        )),
        basic: Some(file("basic", "route:s3cret\n")),
    };
    (files, Arc::new(config))
}

/// A stock cluster stand-in serving HTTPS for one connection: what it was
/// sent and whether the client showed a certificate; `None` when the
/// handshake failed.
fn java(config: Arc<ServerConfig>) -> (String, JoinHandle<Option<(String, bool)>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("https://{}", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        let mut tls = StreamOwned::new(ServerConnection::new(config).unwrap(), socket);
        let mut got = Vec::new();
        let mut buf = [0u8; 4096];
        while !got.windows(4).any(|w| w == b"\r\n\r\n") {
            match tls.read(&mut buf) {
                Ok(0) | Err(_) => return None,
                Ok(n) => got.extend_from_slice(&buf[..n]),
            }
        }
        let showed = tls.conn.peer_certificates().is_some();
        let answer = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}";
        tls.write_all(answer.as_bytes()).unwrap();
        tls.conn.send_close_notify();
        let _ = tls.flush();
        Some((String::from_utf8_lossy(&got).to_ascii_lowercase(), showed))
    });
    (origin, handle)
}

#[test]
fn only_the_route_nodes_own_questions_carry_its_identity() {
    let dir = scratch();
    let (files, config) = pki(dir.as_path());
    let identity = Identity::load(&files).expect("loaded");

    let (origin, handle) = java(Arc::clone(&config));
    let own = identity.own(WAIT, WAIT);
    let answer = own.get(&format!("{origin}/_nodes")).call().expect("asked");
    assert_eq!(answer.status().as_u16(), 200);
    let (sent, showed) = handle.join().unwrap().expect("a handshake");
    assert!(
        showed,
        "the route node's own question presents its certificate"
    );
    // "route:s3cret" in base64.
    assert!(
        sent.contains(&"authorization: basic cm91dGU6czNjcmV0".to_ascii_lowercase()),
        "{sent}"
    );

    let (origin, handle) = java(Arc::clone(&config));
    let answer = identity
        .agent(WAIT, WAIT)
        .get(&format!("{origin}/logs/_doc/1"))
        .header("authorization", "Basic dTpw")
        .call()
        .expect("forwarded");
    assert_eq!(answer.status().as_u16(), 200);
    let (sent, showed) = handle.join().unwrap().expect("a handshake");
    assert!(!showed, "a forwarded request presents no certificate");
    assert!(sent.contains("authorization: basic dtpw"), "{sent}");
    assert!(
        !sent.contains(&"cm91dGU6czNjcmV0".to_ascii_lowercase()),
        "{sent}"
    );
}

#[test]
fn without_the_ca_the_stock_cluster_is_not_trusted() {
    let dir = scratch();
    let (_, config) = pki(dir.as_path());
    let (origin, handle) = java(config);
    let refused = Identity::none()
        .own(WAIT, WAIT)
        .get(&format!("{origin}/_nodes"))
        .call();
    assert!(refused.is_err(), "an unknown CA is refused");
    assert!(handle.join().unwrap().is_none(), "nothing was sent");
    let none = Identity::none().own(WAIT, WAIT);
    assert_eq!(none.authorization("https://java:9200/"), None);
}

#[test]
fn a_file_that_is_not_what_its_setting_holds_is_refused() {
    let dir = scratch();
    let (files, _) = pki(dir.as_path());
    let write = |name: &str, text: &[u8]| {
        let path = dir.as_path().join(name);
        std::fs::write(&path, text).unwrap();
        path
    };
    let refused = |files: StockIdentityFiles| Identity::load(&files).expect_err("refused");
    let missing = dir.as_path().join("missing");
    let why = refused(StockIdentityFiles {
        ca: Some(missing.clone()),
        ..StockIdentityFiles::default()
    });
    assert!(why.contains("cannot be read"), "{why}");
    let why = refused(StockIdentityFiles {
        ca: Some(write("empty.pem", b"not pem at all")),
        ..StockIdentityFiles::default()
    });
    assert!(why.contains("no PEM certificate"), "{why}");
    let why = refused(StockIdentityFiles {
        ca: Some(write("big.pem", &vec![b'x'; (1 << 20) + 1])),
        ..StockIdentityFiles::default()
    });
    assert!(why.contains("larger than 1 MiB"), "{why}");
    let (cert, key) = files.cert_and_key.clone().unwrap();
    let why = refused(StockIdentityFiles {
        cert_and_key: Some((cert.clone(), cert.clone())),
        ..StockIdentityFiles::default()
    });
    assert!(why.contains("no PEM private key"), "{why}");
    let mut two = super::read(&key).unwrap();
    two.extend(super::read(&key).unwrap());
    let why = refused(StockIdentityFiles {
        cert_and_key: Some((cert.clone(), write("two.key", &two))),
        ..StockIdentityFiles::default()
    });
    assert!(why.contains("more than one private key"), "{why}");
    let why = refused(StockIdentityFiles {
        cert_and_key: Some((
            cert,
            write(
                "broken.key",
                b"-----BEGIN PRIVATE KEY-----\n!!\n-----END PRIVATE KEY-----\n",
            ),
        )),
        ..StockIdentityFiles::default()
    });
    assert!(why.contains("is not PEM"), "{why}");
    for bad in [&b":nouser"[..], b"nocolon", b"two\nlines:x", b"\xff:x"] {
        let why = refused(StockIdentityFiles {
            basic: Some(write("bad", bad)),
            ..StockIdentityFiles::default()
        });
        assert!(
            why.contains("user:password") || why.contains("UTF-8"),
            "{why}"
        );
    }
    let crlf = Identity::load(&StockIdentityFiles {
        basic: Some(write("crlf", b"route:s3cret\r\n")),
        ..StockIdentityFiles::default()
    })
    .expect("a line end is left out");
    assert_eq!(
        crlf.own(WAIT, WAIT).authorization("https://java:9200/"),
        Some("Basic cm91dGU6czNjcmV0")
    );
    let loaded = format!("{:?}", Identity::load(&files).unwrap());
    assert!(
        !loaded.contains("s3cret") && !loaded.contains("cm91dGU6"),
        "{loaded}"
    );
}

#[test]
fn the_files_are_read_from_their_node_settings() {
    let vars = |pairs: &'static [(&'static str, &'static str)]| {
        move |key: &str| {
            pairs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| (*v).to_owned())
        }
    };
    let all = StockIdentityFiles::read(&vars(&[
        ("OSS_STOCK_CA_FILE", "/ca.pem"),
        ("OSS_STOCK_SERVICE_CERT_FILE", "/c.pem"),
        ("OSS_STOCK_SERVICE_KEY_FILE", "/k.pem"),
        ("OSS_STOCK_SERVICE_BASIC_FILE", "/basic"),
    ]))
    .unwrap();
    assert_eq!(all.ca.as_deref(), Some(Path::new("/ca.pem")));
    assert_eq!(
        all.cert_and_key,
        Some((PathBuf::from("/c.pem"), PathBuf::from("/k.pem")))
    );
    assert_eq!(all.basic.as_deref(), Some(Path::new("/basic")));
    assert_eq!(
        StockIdentityFiles::read(&vars(&[("OSS_STOCK_CA_FILE", "")])).unwrap(),
        StockIdentityFiles::default()
    );
    let half = StockIdentityFiles::read(&vars(&[("OSS_STOCK_SERVICE_CERT_FILE", "/c.pem")]))
        .expect_err("a certificate without its key");
    assert!(half.contains("set together"), "{half}");
}

#[test]
fn basic_auth_goes_only_over_https_or_this_hosts_loopback() {
    let dir = scratch();
    let path = dir.join("basic");
    std::fs::write(&path, "route:s3cret").unwrap();
    let own = Identity::load(&StockIdentityFiles {
        basic: Some(path),
        ..StockIdentityFiles::default()
    })
    .unwrap()
    .own(WAIT, WAIT);
    for url in [
        "https://java.internal:9200/_nodes",
        "http://127.0.0.1:9200/_nodes",
        "http://localhost:9200/x",
        "http://[::1]:9200/x",
        "http://127.0.0.1/x",
    ] {
        assert_eq!(
            own.authorization(url),
            Some("Basic cm91dGU6czNjcmV0"),
            "{url}"
        );
    }
    for url in [
        "http://java.internal:9200/_nodes",
        "http://10.0.0.7:9200/x",
        "http://localhost.example.com:9200/x",
        "http://[fe80::1]:9200/x",
    ] {
        assert_eq!(own.authorization(url), None, "{url}");
    }
}

#[test]
fn assembly_installs_the_identity_or_stops_on_a_bad_file() {
    let dir = scratch();
    let (files, _) = pki(&dir);
    let upstream = super::super::Upstream::default();
    let bad = StockIdentityFiles {
        basic: Some(dir.join("missing")),
        ..StockIdentityFiles::default()
    };
    let refused = super::install(&upstream, &bad, false).expect_err("a bad file");
    assert!(refused.to_string().contains("cannot be read"), "{refused}");
    assert!(upstream.identity.get().is_none(), "nothing installed");
    super::install(&upstream, &files, true).expect("installed");
    assert!(
        upstream.guarded.load(std::sync::atomic::Ordering::Relaxed),
        "a node checking requests is guarded"
    );
    assert_eq!(
        upstream
            .identity()
            .own(WAIT, WAIT)
            .authorization("https://java:9200/"),
        Some("Basic cm91dGU6czNjcmV0")
    );
}

// docs/specs/unlisted-indices AC-38
#[test]
fn an_identity_speaks_where_it_is_sent() {
    let dir = scratch();
    let (files, _) = pki(&dir);
    let cert_only = Identity::load(&StockIdentityFiles {
        basic: None,
        ..files.clone()
    })
    .unwrap();
    assert!(cert_only.speaks_to("https://java:9200"));
    assert!(
        !cert_only.speaks_to("http://java:9200"),
        "a certificate needs tls"
    );
    assert!(!cert_only.speaks_to("http://127.0.0.1:9200"));
    let basic_only = Identity::load(&StockIdentityFiles {
        basic: files.basic.clone(),
        ..StockIdentityFiles::default()
    })
    .unwrap();
    assert!(basic_only.speaks_to("https://java:9200"));
    assert!(basic_only.speaks_to("http://127.0.0.1:9200"));
    assert!(!basic_only.speaks_to("http://java:9200"));
    assert!(!Identity::none().speaks_to("https://java:9200"));
}
