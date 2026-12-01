//! A plugin server for the tests: one misbehaviour per server.

#![allow(dead_code, missing_docs)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use oss_ext_grpc::wire::{
    CALL_PATH, DESCRIBE_PATH, encode_call_response, encode_describe_response, frame,
    parse_call_request,
};
use tokio::net::UnixListener;

#[derive(Clone, Copy, Debug)]
pub enum Behaviour {
    /// Answers `<point>:<input>` and a manifest.
    Answer,
    /// Answers after this long.
    Slow(Duration),
    /// Reads the request and never answers.
    Hang,
    /// Closes the connection at the first request.
    Drop,
    /// Closes the first connection at its first request; later ones answer.
    DropFirstConnection,
    /// Answers a frame whose message is not a `CallResponse`.
    Malformed,
    /// Answers an output this many bytes over what the caller allows.
    Over(usize),
    /// Answers the plugin's own refusal of the input.
    Refuses,
    /// Describes itself with a manifest of this many bytes.
    Manifest(usize),
    /// Answers a gRPC error with this status code and message, with no body.
    GrpcError(u8, &'static str),
    /// Answers a message exactly as long as the caller's bound allows.
    ExactBound,
}

/// The manifest the server describes itself with: one point, `rest`.
pub const MANIFEST: &[u8] =
    br#"{"plugin":{"id":"test","version":"1.0.0","api":"1.0"},"points":[{"name":"rest","version":1}]}"#;

pub struct TestServer {
    pub path: PathBuf,
    pub connections: Arc<AtomicUsize>,
}

static N: AtomicUsize = AtomicUsize::new(0);

pub fn socket_path(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "oss-grpc-{tag}-{}-{}.sock",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ))
}

impl TestServer {
    pub fn start(behaviour: Behaviour) -> Self {
        let path = socket_path("srv");
        let _ = std::fs::remove_file(&path);
        let connections = Arc::new(AtomicUsize::new(0));
        let (p, c) = (path.clone(), connections.clone());
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            rt.block_on(async move {
                let listener = UnixListener::bind(&p).expect("bind");
                ready_tx.send(()).expect("ready");
                loop {
                    let (stream, _) = listener.accept().await.expect("accept");
                    let nth = c.fetch_add(1, Ordering::SeqCst);
                    tokio::spawn(serve(stream, behaviour, nth));
                }
            });
        });
        ready_rx.recv().expect("server up");
        Self { path, connections }
    }
}

async fn serve<S>(stream: S, behaviour: Behaviour, nth: usize)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let mut conn = match h2::server::handshake(stream).await {
        Ok(c) => c,
        Err(_) => return,
    };
    while let Some(Ok((request, respond))) = conn.accept().await {
        if matches!(behaviour, Behaviour::Drop)
            || matches!(behaviour, Behaviour::DropFirstConnection) && nth == 0
        {
            return; // the connection is dropped with the request unanswered
        }
        tokio::spawn(handle(request, respond, behaviour));
    }
}

async fn handle(
    request: http::Request<h2::RecvStream>,
    mut respond: h2::server::SendResponse<Bytes>,
    behaviour: Behaviour,
) {
    let path = request.uri().path().to_owned();
    let mut body = request.into_body();
    let mut received = Vec::new();
    while let Some(Ok(chunk)) = body.data().await {
        let _ = body.flow_control().release_capacity(chunk.len());
        received.extend_from_slice(&chunk);
    }
    let message: &[u8] = received.get(5..).unwrap_or(&[]);
    if let Behaviour::GrpcError(code, message) = behaviour {
        let response = http::Response::builder()
            .status(200)
            .header("content-type", "application/grpc")
            .header("grpc-status", code.to_string())
            .header("grpc-message", message)
            .body(())
            .expect("response");
        let _ = respond.send_response(response, true);
        return;
    }
    let answer = match (&path[..], behaviour) {
        (_, Behaviour::Hang) => std::future::pending().await,
        (_, Behaviour::Slow(d)) => {
            tokio::time::sleep(d).await;
            reply(&path, message, 0)
        }
        (_, Behaviour::Malformed) => vec![0x0a, 0x7f],
        (_, Behaviour::Over(extra)) => {
            let max = parse_call_request(message, usize::MAX).map_or(0, |r| r.max_out);
            encode_call_response(0, &vec![b'x'; max.saturating_add(extra)], b"")
        }
        (_, Behaviour::Manifest(n)) if path == DESCRIBE_PATH => {
            encode_describe_response(&vec![b'm'; n])
        }
        (_, Behaviour::ExactBound) if path == CALL_PATH => {
            let max = parse_call_request(message, usize::MAX).map_or(0, |r| r.max_out);
            // A message of exactly `max_out + RESPONSE_OVERHEAD` bytes: a success
            // whose detail is padding, sized so the encoded message is that long.
            let want = max.saturating_add(oss_ext_grpc::wire::RESPONSE_OVERHEAD);
            let pad = (0..=want)
                .rev()
                .find(|p| encode_call_response(0, b"", &vec![b'p'; *p]).len() == want)
                .expect("a padding that makes the message exactly that long");
            encode_call_response(0, b"", &vec![b'p'; pad])
        }
        (_, Behaviour::Refuses) => encode_call_response(2, b"", b"bad input"),
        _ => reply(&path, message, 0),
    };
    let response = http::Response::builder()
        .status(200)
        .header("content-type", "application/grpc")
        .body(())
        .expect("response");
    let Ok(mut send) = respond.send_response(response, false) else {
        return;
    };
    let _ = send.send_data(Bytes::from(frame(&answer)), false);
    let mut trailers = http::HeaderMap::new();
    trailers.insert("grpc-status", "0".parse().expect("value"));
    let _ = send.send_trailers(trailers);
}

fn reply(path: &str, message: &[u8], status: u32) -> Vec<u8> {
    if path == DESCRIBE_PATH {
        return encode_describe_response(MANIFEST);
    }
    assert_eq!(path, CALL_PATH);
    let r = parse_call_request(message, usize::MAX).expect("a well-formed request");
    let mut out = format!("{}:", r.point).into_bytes();
    out.extend_from_slice(r.input);
    encode_call_response(status, &out, b"")
}

/// A CA and the certificates it signed, as PEM.
pub struct Pki {
    pub ca: String,
    /// The plugin's certificate and key, for the name `plugin.test`.
    pub server_cert: String,
    pub server_key: String,
    /// The node's certificate and key.
    pub client_cert: String,
    pub client_key: String,
}

impl Pki {
    pub fn new() -> Self {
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
        Self {
            ca: ca.pem(),
            server_cert,
            server_key,
            client_cert,
            client_key,
        }
    }

    /// The node's settings: trusts this CA, presents its client certificate.
    pub fn client(&self, server_name: &str) -> oss_ext_grpc::Tls {
        oss_ext_grpc::Tls::from_pem(
            self.ca.as_bytes(),
            self.client_cert.as_bytes(),
            self.client_key.as_bytes(),
            server_name,
        )
        .expect("client settings")
    }
}

pub struct TlsServer {
    pub addr: std::net::SocketAddr,
    pub connections: Arc<AtomicUsize>,
    /// Handshakes the server refused.
    pub refused: Arc<AtomicUsize>,
}

impl TlsServer {
    /// A server on loopback presenting `pki`'s plugin certificate and
    /// requiring a client certificate signed by `pki`'s CA.
    pub fn start(behaviour: Behaviour, pki: &Pki) -> Self {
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
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = listener.local_addr().expect("addr");
        let connections = Arc::new(AtomicUsize::new(0));
        let refused = Arc::new(AtomicUsize::new(0));
        let (c, f) = (connections.clone(), refused.clone());
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).expect("listener");
                loop {
                    let (tcp, _) = listener.accept().await.expect("accept");
                    let nth = c.fetch_add(1, Ordering::SeqCst);
                    let (acceptor, f) = (acceptor.clone(), f.clone());
                    tokio::spawn(async move {
                        match acceptor.accept(tcp).await {
                            Ok(stream) => serve(stream, behaviour, nth).await,
                            Err(_) => {
                                f.fetch_add(1, Ordering::SeqCst);
                            }
                        }
                    });
                }
            });
        });
        Self {
            addr,
            connections,
            refused,
        }
    }
}
