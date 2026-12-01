//! A gRPC plugin named by the policy (docs/specs/plugin-system slice 6):
//! described once at start over its Unix socket or over TCP with mutual TLS,
//! served calls, and shown in
//! the status route as ready, or as refused with the reason when it cannot be
//! reached.

#![cfg(feature = "plugins-grpc")]

use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;

use bytes::Bytes;
use oss_ext_grpc::wire::{
    CALL_PATH, DESCRIBE_PATH, encode_call_response, encode_describe_response, frame,
    parse_call_request,
};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::lifecycle_bus::Bus;
use oss_node::plugins::{GRPC_CONNECTION_BYTES, Policy, install, load_grpc};
use oss_rest::{Router, Server};
use tokio::net::UnixListener;

use crate::support;

const MANIFEST: &[u8] = br#"{"plugin":{"id":"grpcecho","version":"1.0.0","api":"1.0"},"points":[{"name":"rest","version":1}]}"#;

fn socket(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("oss-node-grpc-{tag}-{}.sock", std::process::id()))
}

/// A plugin process: answers `Describe` with its manifest and `Call` with the input.
fn serve(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
    let path = path.to_owned();
    let (up_tx, up_rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async move {
            let listener = UnixListener::bind(&path).expect("bind");
            up_tx.send(()).expect("up");
            loop {
                let (stream, _) = listener.accept().await.expect("accept");
                tokio::spawn(answer(stream));
            }
        });
    });
    up_rx.recv().expect("server up");
}

/// Answers one connection: `Describe` with the manifest, `Call` with its input.
async fn answer<S>(stream: S)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let mut conn = h2::server::handshake(stream).await.expect("h2");
    while let Some(Ok((request, mut respond))) = conn.accept().await {
        tokio::spawn(async move {
            let path = request.uri().path().to_owned();
            let mut body = request.into_body();
            let mut got = Vec::new();
            while let Some(Ok(chunk)) = body.data().await {
                let _ = body.flow_control().release_capacity(chunk.len());
                got.extend_from_slice(&chunk);
            }
            let answer = if path == DESCRIBE_PATH {
                encode_describe_response(MANIFEST)
            } else {
                assert_eq!(path, CALL_PATH);
                let r = parse_call_request(&got[5..], usize::MAX).expect("request");
                encode_call_response(0, r.input, b"")
            };
            let response = http::Response::builder()
                .status(200)
                .header("content-type", "application/grpc")
                .body(())
                .expect("response");
            let mut send = respond.send_response(response, false).expect("send");
            send.send_data(Bytes::from(frame(&answer)), false)
                .expect("data");
            let mut trailers = http::HeaderMap::new();
            trailers.insert("grpc-status", "0".parse().expect("value"));
            send.send_trailers(trailers).expect("trailers");
        });
    }
}

/// PEM files of a CA, a plugin certificate for `plugin.test` and a node
/// certificate, written to a fresh directory.
struct Pki {
    dir: PathBuf,
    server_cert: String,
    server_key: String,
    ca: String,
}

impl Pki {
    fn new(tag: &str) -> Self {
        use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};
        let ca_key = KeyPair::generate().expect("key");
        let mut params = CertificateParams::new(Vec::<String>::new()).expect("params");
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca = params.self_signed(&ca_key).expect("ca");
        let leaf = |name: &str| {
            let key = KeyPair::generate().expect("key");
            let cert = CertificateParams::new(vec![name.to_owned()])
                .expect("params")
                .signed_by(&key, &ca, &ca_key)
                .expect("signed");
            (cert.pem(), key.serialize_pem())
        };
        let (server_cert, server_key) = leaf("plugin.test");
        let (client_cert, client_key) = leaf("node.test");
        let dir =
            std::env::temp_dir().join(format!("oss-node-grpc-tls-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        for (name, text) in [
            ("ca.pem", ca.pem()),
            ("node.pem", client_cert),
            ("node.key", client_key),
        ] {
            std::fs::write(dir.join(name), text).expect("write");
        }
        Self {
            dir,
            server_cert,
            server_key,
            ca: ca.pem(),
        }
    }

    fn tls_json(&self, key_file: &str) -> String {
        format!(
            r#"{{"ca":"{}","cert":"{}","key":"{}","server_name":"plugin.test"}}"#,
            self.dir.join("ca.pem").display(),
            self.dir.join("node.pem").display(),
            self.dir.join(key_file).display()
        )
    }
}

/// A plugin process on loopback TCP that requires a node certificate signed
/// by `pki`'s CA.
fn serve_tls(pki: &Pki) -> std::net::SocketAddr {
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from_pem_slice(pki.ca.as_bytes()).expect("ca"))
        .expect("root");
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
        Arc::new(roots),
        provider.clone(),
    )
    .build()
    .expect("verifier");
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("versions")
        .with_client_cert_verifier(verifier)
        .with_single_cert(
            vec![CertificateDer::from_pem_slice(pki.server_cert.as_bytes()).expect("cert")],
            PrivateKeyDer::from_pem_slice(pki.server_key.as_bytes()).expect("key"),
        )
        .expect("server settings");
    config.alpn_protocols = vec![b"h2".to_vec()];
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener).expect("listener");
            loop {
                let (tcp, _) = listener.accept().await.expect("accept");
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    if let Ok(stream) = acceptor.accept(tcp).await {
                        answer(stream).await;
                    }
                });
            }
        });
    });
    addr
}

/// A budget whose `Extensions` pool holds `bytes`.
fn pool(bytes: usize) -> MemoryBudget {
    let config = BudgetConfig::new(64 << 20);
    let config = if bytes == 0 {
        config
    } else {
        config.with_pool(Pool::Extensions, bytes).expect("fits")
    };
    MemoryBudget::new(&config)
}

fn policy(path: &std::path::Path, extra: &str) -> String {
    format!(
        r#"{{"plugins":[{{"id":"grpcecho","tier":"grpc","socket":"{}"{extra}}}]}}"#,
        path.display()
    )
}

/// The status route's answer after the node loads `policy_text`'s gRPC plugins.
fn status(policy_text: &str) -> (serde_json::Value, Server) {
    let loaded = load_grpc(&Policy::parse(policy_text).expect("policy"), &pool(1 << 20));
    let backend: Arc<dyn oss_ext::host::Backend> = Arc::new(oss_ext::host::NoBackend);
    let router = install(
        Router::new(),
        policy_text,
        &loaded,
        &backend,
        || 0,
        &Bus::default(),
    )
    .expect("installs");
    let budget = MemoryBudget::new(&support::budget_config());
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    let r = support::request(
        server.local_addr(),
        "GET",
        "/_plugins/_serverless/plugins",
        None,
    );
    (serde_json::from_str(&r.text()).expect("json"), server)
}

// docs/specs/plugin-system slice 6: a plugin on a socket is described at start, ready, and answers calls.
#[test]
fn a_plugin_on_a_socket_is_described_at_start_and_serves_calls() {
    let path = socket("ok");
    serve(&path);
    let text = policy(&path, r#","deadline_ms":2000"#);
    let loaded = load_grpc(&Policy::parse(&text).expect("policy"), &pool(1 << 20));
    let plugin = loaded.get("grpcecho").expect("registered");
    assert_eq!(plugin.call("rest", b"hi", 64).expect("call"), b"hi");
    let (v, server) = status(&text);
    server.shutdown();
    assert_eq!(v["plugins"][0]["state"], "ready", "{v}");
    assert_eq!(v["plugins"][0]["tier"], "grpc", "{v}");
}

// docs/specs/plugin-system slice 6: a plugin that cannot be reached, or names no socket, is refused alone and says why.
#[test]
fn a_plugin_that_cannot_be_reached_is_refused_alone_and_says_why() {
    let reason = |text: String| {
        let (v, server) = status(&text);
        server.shutdown();
        assert_eq!(v["plugins"][0]["state"], "refused", "{v}");
        v["plugins"][0]["reason"]
            .as_str()
            .expect("reason")
            .to_owned()
    };
    let absent = policy(&socket("absent"), r#","deadline_ms":500"#);
    assert!(reason(absent).contains("could not be reached where the policy says it listens"));
    let bare = r#"{"plugins":[{"id":"grpcecho","tier":"grpc"}]}"#.to_owned();
    assert!(reason(bare).contains("names no socket and no endpoint"));
}

fn tcp_policy(addr: std::net::SocketAddr, tls: &str) -> String {
    format!(
        r#"{{"plugins":[{{"id":"grpcecho","tier":"grpc","endpoint":"{addr}","tls":{tls},"deadline_ms":2000}}]}}"#
    )
}

// docs/specs/plugin-system slice 6: a plugin on TCP with mutual TLS is described at start, ready, and answers calls.
#[test]
fn a_plugin_over_mutual_tls_is_described_at_start_and_serves_calls() {
    let pki = Pki::new("ok");
    let addr = serve_tls(&pki);
    let text = tcp_policy(addr, &pki.tls_json("node.key"));
    let loaded = load_grpc(&Policy::parse(&text).expect("policy"), &pool(1 << 20));
    let plugin = loaded.get("grpcecho").expect("registered");
    assert_eq!(plugin.call("rest", b"hi", 64).expect("call"), b"hi");
    let (v, server) = status(&text);
    server.shutdown();
    assert_eq!(v["plugins"][0]["state"], "ready", "{v}");
}

// docs/specs/plugin-system slice 6: TLS files that are missing, too large or unusable refuse that plugin alone, saying why.
#[test]
fn a_plugin_whose_tls_files_cannot_be_used_is_refused_and_says_why() {
    let pki = Pki::new("bad");
    let addr = serve_tls(&pki);
    std::fs::write(
        pki.dir.join("big.key"),
        vec![b'k'; oss_ext_grpc::MAX_PEM_BYTES + 1],
    )
    .expect("write");
    std::fs::write(pki.dir.join("junk.key"), b"not a key").expect("write");
    for (file, why) in [
        ("absent.key", "names a tls file that cannot be read"),
        ("big.key", "names a tls file over 64 KiB"),
        ("junk.key", "the key is not a PEM private key"),
    ] {
        let (v, server) = status(&tcp_policy(addr, &pki.tls_json(file)));
        server.shutdown();
        assert_eq!(v["plugins"][0]["state"], "refused", "{v}");
        assert!(
            v["plugins"][0]["reason"]
                .as_str()
                .expect("reason")
                .contains(why),
            "{v}"
        );
    }
}

// docs/specs/plugin-system AC-16: with the Extensions pool at 0 no gRPC plugin loads, and the reason says so.
#[test]
fn with_the_extensions_pool_at_zero_no_grpc_plugin_loads() {
    let path = socket("nopool");
    serve(&path);
    let loaded = load_grpc(
        &Policy::parse(&policy(&path, "")).expect("policy"),
        &pool(0),
    );
    let plugin = loaded.get("grpcecho").expect("registered");
    let why = format!("{:?}", plugin.read_manifest().unwrap_err());
    assert!(why.contains("the Extensions pool is 0"), "{why}");
}

// docs/specs/plugin-system AC-16: a gRPC plugin holds its connection's buffers for its life, and each
// call holds its body and response ceiling while it runs; a call the pool cannot hold is 429.
#[test]
fn a_grpc_call_reserves_its_body_and_response_ceiling_and_a_full_pool_is_429() {
    let path = socket("pool");
    serve(&path);
    let overhead = oss_ext_grpc::wire::RESPONSE_OVERHEAD;
    let budget = pool(GRPC_CONNECTION_BYTES + 2 + 64 + overhead);
    let text = policy(&path, r#","deadline_ms":2000"#);
    let loaded = load_grpc(&Policy::parse(&text).expect("policy"), &budget);
    assert_eq!(
        budget.in_use(Pool::Extensions),
        GRPC_CONNECTION_BYTES,
        "the connection's buffers"
    );
    let plugin = loaded.get("grpcecho").expect("registered");
    // Exactly what the pool has left: body 2, ceiling 64, the response overhead.
    assert_eq!(plugin.call("rest", b"hi", 64).expect("fits exactly"), b"hi");
    assert_eq!(
        budget.in_use(Pool::Extensions),
        GRPC_CONNECTION_BYTES,
        "the call gave it back"
    );
    let e = plugin.call("rest", b"hi", 65).unwrap_err();
    assert_eq!(e.http_status(), 429, "one byte more than the pool holds");
    // A plugin the pool cannot give a connection's buffers is refused at load.
    let small = pool(GRPC_CONNECTION_BYTES - 1);
    let refused = load_grpc(&Policy::parse(&text).expect("policy"), &small);
    let why = format!("{:?}", refused["grpcecho"].read_manifest().unwrap_err());
    assert!(
        why.contains("cannot hold the buffers of its connection"),
        "{why}"
    );
}
