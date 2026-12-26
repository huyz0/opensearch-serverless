//! Requests forwarded to a Java node serving HTTPS.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread::JoinHandle;

use oss_rest::{Request, Response, RestError};
use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair, SanType};
use rustls::pki_types::PrivateKeyDer;
use rustls::pki_types::pem::PemObject;
use rustls::{ServerConfig, ServerConnection, StreamOwned};

use super::super::Forward;
use super::super::upstreams::Upstreams;
use super::Relay;
use super::tests::{known, raw, serve_with};

/// A CA's PEM and a server configuration for 127.0.0.1 (or another
/// address) it signed; the server asks for a client certificate but takes
/// none, as the plugin's OPTIONAL client auth does.
fn node(san: SanType) -> (String, Arc<ServerConfig>) {
    let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_key = KeyPair::generate().unwrap();
    let ca_cert = ca.self_signed(&ca_key).unwrap();
    let mut leaf = CertificateParams::new(Vec::<String>::new()).unwrap();
    leaf.subject_alt_names = vec![san];
    let key = KeyPair::generate().unwrap();
    let leaf = leaf.signed_by(&key, &ca_cert, &ca_key).unwrap();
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
    (ca_cert.pem(), Arc::new(config))
}

/// A Java node stand-in serving HTTPS for one connection: what it was sent,
/// and whether the client showed a certificate; `None` when the handshake
/// failed.
fn java(config: Arc<ServerConfig>) -> (String, JoinHandle<Option<(String, bool)>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("https://{}", listener.local_addr().unwrap());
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
        let body = r#"{"ok":true}"#;
        let answer = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        tls.write_all(answer.as_bytes()).unwrap();
        tls.conn.send_close_notify();
        let _ = tls.flush();
        Some((String::from_utf8_lossy(&got).into_owned(), showed))
    });
    (base, handle)
}

fn forward(relay: &Relay, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
    relay.forward(req, resp)
}

fn relay_to(base: String, cas: &str) -> oss_rest::Server {
    let upstreams = Arc::new(Upstreams::over_https());
    upstreams.set(known(vec![base], 100 << 20));
    let client = oss_stock_tls::http_client(cas.as_bytes(), true).unwrap();
    serve_with(Relay::over_tls(upstreams, 2, client), forward)
}

const GET: &[u8] = b"GET /_cat/indices HTTP/1.1\r\nhost: a\r\nauthorization: Basic dTpw\r\nx-oss-client-dn: CN=admin\r\nx-client-cert: forged\r\nconnection: close\r\n\r\n";

#[test]
fn a_request_reaches_a_node_serving_https_with_its_credentials_and_no_certificate() {
    let (cas, config) = node(SanType::IpAddress([127, 0, 0, 1].into()));
    let (base, handle) = java(config);
    let server = relay_to(base, &cas);
    let (status, body) = raw(&server, GET);
    assert_eq!((status, body.as_str()), (200, r#"{"ok":true}"#));
    let (sent, showed) = handle.join().unwrap().expect("a handshake");
    let sent = sent.to_ascii_lowercase();
    assert!(sent.starts_with("get /_cat/indices http/1.1"), "{sent}");
    assert!(sent.contains("authorization: basic dtpw"), "{sent}");
    assert!(!showed, "the member presents no certificate");
    // What a TLS front says of a client's certificate never comes from a client.
    assert!(
        !sent.contains("x-oss-client-dn") && !sent.contains("x-client-cert"),
        "{sent}"
    );
}

#[test]
fn a_node_whose_certificate_does_not_check_out_is_never_sent_the_request() {
    // Signed by a CA the member does not trust.
    let (_, config) = node(SanType::IpAddress([127, 0, 0, 1].into()));
    let (other_cas, _) = node(SanType::IpAddress([127, 0, 0, 1].into()));
    let (base, handle) = java(config);
    let server = relay_to(base, &other_cas);
    // Passed over as a node refusing the connect would be, and named.
    let (status, body) = raw(&server, GET);
    assert_eq!(status, 503, "{body}");
    assert!(body.contains("invalid peer certificate"), "{body}");
    assert!(handle.join().unwrap().is_none());
    // Naming another address, with hostname verification on.
    let (cas, config) = node(SanType::IpAddress([10, 0, 0, 1].into()));
    let (base, handle) = java(config);
    let server = relay_to(base, &cas);
    let (status, body) = raw(&server, GET);
    assert_eq!(status, 503, "{body}");
    assert!(body.contains("not valid for name"), "{body}");
    assert!(handle.join().unwrap().is_none());
}

#[test]
fn a_node_failing_the_handshake_is_passed_over_for_the_next() {
    let (_, bad) = node(SanType::IpAddress([127, 0, 0, 1].into()));
    let (cas, good) = node(SanType::IpAddress([127, 0, 0, 1].into()));
    let (first, from_first) = java(bad);
    let (second, from_second) = java(good);
    let upstreams = Arc::new(Upstreams::over_https());
    upstreams.set(known(vec![first, second], 100 << 20));
    let client = oss_stock_tls::http_client(cas.as_bytes(), true).unwrap();
    let server = serve_with(Relay::over_tls(Arc::clone(&upstreams), 2, client), forward);
    // Whichever node the turn starts at, the request ends at the good one.
    assert_eq!(raw(&server, GET).0, 200);
    let (bad_got, good_got) = (from_first.join().unwrap(), from_second.join().unwrap());
    assert!(bad_got.is_none());
    assert!(good_got.is_some());
}

#[test]
fn plain_http_still_goes_over_tcp_alone() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        let (mut socket, _): (TcpStream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let _ = socket.read(&mut buf).unwrap();
        socket
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok")
            .unwrap();
    });
    let (cas, _) = node(SanType::IpAddress([127, 0, 0, 1].into()));
    let server = relay_to(base, &cas);
    assert_eq!(raw(&server, GET), (200, "ok".to_owned()));
    handle.join().unwrap();
}

/// The member's HTTPS client as its settings give it: the rig CA in a
/// config directory, and `extra` settings lines.
fn client_from_settings(cas: &str, extra: &str) -> Arc<rustls::ClientConfig> {
    use crate::boot::persisted::node_settings::{Inputs, NodeSettings, transport_tls_key};
    let dir = oss_testkit::TempDir::new("stock-https-client");
    std::fs::write(dir.path().join("root-ca.pem"), cas).unwrap();
    let settings = NodeSettings::load(&Inputs {
        args: &[],
        env: vec![("OPENSEARCH_PATH_CONF".to_owned(), dir.path().display().to_string())],
        file: Some((
            "opensearch.yml".to_owned(),
            format!(
                "plugins.security.ssl.http.enabled: true\nplugins.security.ssl.http.pemtrustedcas_filepath: root-ca.pem\n{extra}"
            ),
        )),
        is_persisted: &|_| false,
        is_node_local: &transport_tls_key,
    })
    .unwrap();
    super::super::super::http_tls::read(&settings)
        .unwrap()
        .expect("https")
        .client
}

#[test]
fn the_transports_hostname_flag_off_lets_a_certificate_naming_another_address_in() {
    for (extra, reaches) in [
        ("", false),
        ("transport.ssl.enforce_hostname_verification: false\n", true),
    ] {
        let (cas, config) = node(SanType::IpAddress([10, 0, 0, 1].into()));
        let (base, handle) = java(config);
        let upstreams = Arc::new(Upstreams::over_https());
        upstreams.set(known(vec![base], 100 << 20));
        let server = serve_with(
            Relay::over_tls(upstreams, 2, client_from_settings(&cas, extra)),
            forward,
        );
        let (status, body) = raw(&server, GET);
        assert_eq!(status, if reaches { 200 } else { 503 }, "{extra}: {body}");
        assert_eq!(handle.join().unwrap().is_some(), reaches, "{extra}");
    }
}

#[test]
fn with_https_nodes_the_listener_binds_loopback_only() {
    use super::super::super::committed::Committed;
    use crate::boot::persisted::node_settings::{Inputs, NodeSettings, transport_tls_key};
    let (cas, _) = node(SanType::IpAddress([127, 0, 0, 1].into()));
    let dir = oss_testkit::TempDir::new("stock-https-listen");
    std::fs::write(dir.path().join("root-ca.pem"), cas).unwrap();
    let serve = |address: &str| {
        let settings = NodeSettings::load(&Inputs {
            args: &[format!("-Eserverless.node.http_addr={address}")],
            env: vec![("OPENSEARCH_PATH_CONF".to_owned(), dir.path().display().to_string())],
            file: Some((
                "opensearch.yml".to_owned(),
                "plugins.security.ssl.http.enabled: true\nplugins.security.ssl.http.pemtrustedcas_filepath: root-ca.pem\n"
                    .to_owned(),
            )),
            is_persisted: &|_| false,
            is_node_local: &transport_tls_key,
        })
        .unwrap();
        super::super::listen::serve(
            &settings,
            Arc::new(Committed::default()),
            "me",
            Arc::new(Silent),
            None,
        )
    };
    let error = serve("0.0.0.0:0").err().expect("refused off loopback");
    assert!(error.contains("serve HTTPS"), "{error}");
    assert!(serve("127.0.0.1:0").unwrap().is_some());
}

/// Asks that never answer.
struct Silent;

impl super::super::upstreams::AskInfo for Silent {
    fn ask(
        &self,
        _: &oss_transport::node::DiscoveryNode,
        _: &dyn Fn() -> bool,
    ) -> Result<oss_stock_wire::nodes::PeerInfo, String> {
        Err("silent".to_owned())
    }
}

/// A CA, and a member certificate and key for 127.0.0.1 it signed, PEM.
fn member_pems() -> (String, String, String) {
    let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_key = KeyPair::generate().unwrap();
    let ca_cert = ca.self_signed(&ca_key).unwrap();
    let mut leaf = CertificateParams::new(Vec::<String>::new()).unwrap();
    leaf.subject_alt_names = vec![SanType::IpAddress([127, 0, 0, 1].into())];
    let key = KeyPair::generate().unwrap();
    let leaf = leaf.signed_by(&key, &ca_cert, &ca_key).unwrap();
    (ca_cert.pem(), leaf.pem(), key.serialize_pem())
}

#[test]
fn with_its_own_certificate_the_member_serves_https_off_loopback_too() {
    use super::super::super::committed::Committed;
    use crate::boot::persisted::node_settings::{Inputs, NodeSettings, transport_tls_key};
    let (cas, cert, key) = member_pems();
    let dir = oss_testkit::TempDir::new("stock-https-serve");
    std::fs::write(dir.path().join("root-ca.pem"), &cas).unwrap();
    std::fs::write(dir.path().join("member.pem"), cert).unwrap();
    std::fs::write(dir.path().join("member-key.pem"), key).unwrap();
    let serve = |address: &str, yml: &str| {
        let settings = NodeSettings::load(&Inputs {
            args: &[format!("-Eserverless.node.http_addr={address}")],
            env: vec![(
                "OPENSEARCH_PATH_CONF".to_owned(),
                dir.path().display().to_string(),
            )],
            file: Some(("opensearch.yml".to_owned(), yml.to_owned())),
            is_persisted: &|_| false,
            is_node_local: &transport_tls_key,
        })
        .unwrap();
        super::super::listen::serve(
            &settings,
            Arc::new(Committed::default()),
            "me",
            Arc::new(Silent),
            None,
        )
    };
    let yml = "plugins.security.ssl.http.enabled: true\n\
               plugins.security.ssl.http.pemtrustedcas_filepath: root-ca.pem\n\
               plugins.security.ssl.http.pemcert_filepath: member.pem\n\
               plugins.security.ssl.http.pemkey_filepath: member-key.pem\n";
    let listening = serve("0.0.0.0:0", yml).unwrap().expect("listening");
    let port = listening.address().port();
    assert_ne!(port, 0);
    assert!(listening.address().ip().is_unspecified());
    assert!(listening.inner_address().ip().is_loopback());
    let agent = crate::plugin_proxy::relay::agent_over(
        std::time::Duration::from_secs(3),
        std::time::Duration::from_secs(10),
        super::super::https::Tls(oss_stock_tls::http_client(cas.as_bytes(), true).unwrap()),
    );
    let mut answer = agent
        .get(format!(
            "https://127.0.0.1:{port}/_cluster/health?local=true"
        ))
        .call()
        .expect("an answer over HTTPS");
    // Off loopback by its public address, though its server is on loopback:
    // until the Java nodes said they run no security plugin, a local read is
    // refused, served over TLS.
    assert_eq!(answer.status().as_u16(), 503);
    let body = answer.body_mut().read_to_string().unwrap();
    assert!(body.contains("security plugin"), "{body}");
    // Plain HTTP to it is no answer.
    let plain = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    plain
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    let mut plain = plain;
    plain
        .write_all(b"GET / HTTP/1.1\r\nhost: a\r\n\r\n")
        .unwrap();
    let mut buf = [0u8; 64];
    let got = plain
        .read(&mut buf)
        .expect("an end or an alert, not a wait");
    // The connection ends, or a TLS alert record comes back.
    assert!(got == 0 || buf[0] == 0x15, "{:?}", &buf[..got]);
    // A certificate without its key is refused by name.
    let half = "plugins.security.ssl.http.enabled: true\n\
                plugins.security.ssl.http.pemtrustedcas_filepath: root-ca.pem\n\
                plugins.security.ssl.http.pemcert_filepath: member.pem\n";
    let error = serve("127.0.0.1:0", half).err().expect("refused");
    assert!(
        error.contains("without [plugins.security.ssl.http.pemkey_filepath]"),
        "{error}"
    );
    let other = half.replace(
        "pemcert_filepath: member.pem",
        "pemkey_filepath: member-key.pem",
    );
    let error = serve("127.0.0.1:0", &other).err().expect("refused");
    assert!(
        error.contains("without [plugins.security.ssl.http.pemcert_filepath]"),
        "{error}"
    );
}

/// The member's settings with `yml` read from a config directory holding
/// the PEM files, listening on `address`.
fn member_settings(
    dir: &std::path::Path,
    address: &str,
    yml: &str,
) -> crate::boot::persisted::node_settings::NodeSettings {
    use crate::boot::persisted::node_settings::{Inputs, NodeSettings, transport_tls_key};
    NodeSettings::load(&Inputs {
        args: &[format!("-Eserverless.node.http_addr={address}")],
        env: vec![("OPENSEARCH_PATH_CONF".to_owned(), dir.display().to_string())],
        file: Some(("opensearch.yml".to_owned(), yml.to_owned())),
        is_persisted: &|_| false,
        is_node_local: &transport_tls_key,
    })
    .unwrap()
}

const SERVING: &str = "plugins.security.ssl.http.enabled: true\n\
                       plugins.security.ssl.http.pemtrustedcas_filepath: root-ca.pem\n\
                       plugins.security.ssl.http.pemcert_filepath: member.pem\n\
                       plugins.security.ssl.http.pemkey_filepath: member-key.pem\n";

#[test]
fn a_certificate_or_key_the_member_cannot_serve_refuses_it_before_it_joins() {
    use super::super::listen::check;
    let (cas, cert, key) = member_pems();
    let (_, _, other_key) = member_pems();
    let dir = oss_testkit::TempDir::new("stock-https-check");
    std::fs::write(dir.path().join("root-ca.pem"), &cas).unwrap();
    std::fs::write(dir.path().join("member.pem"), &cert).unwrap();
    std::fs::write(dir.path().join("member-key.pem"), &key).unwrap();
    let at = |address: &str, yml: &str| check(&member_settings(dir.path(), address, yml));

    assert_eq!(at("0.0.0.0:0", SERVING), Ok(()));
    assert_eq!(at("0.0.0.0:0", ""), Ok(()), "no HTTPS asked");
    // Left to the listener, which warns and serves no HTTP.
    assert_eq!(at("not an address", SERVING), Ok(()));

    std::fs::write(dir.path().join("member-key.pem"), &other_key).unwrap();
    let why = at("0.0.0.0:0", SERVING).expect_err("another certificate's key");
    assert!(why.contains("the member's https certificate"), "{why}");
    assert!(why.contains("do not match"), "{why}");

    std::fs::write(dir.path().join("member-key.pem"), "not a key").unwrap();
    let why = at("0.0.0.0:0", SERVING).expect_err("an unreadable key");
    assert!(why.contains("the member's https certificate"), "{why}");

    std::fs::remove_file(dir.path().join("member.pem")).unwrap();
    std::fs::write(dir.path().join("member-key.pem"), &key).unwrap();
    let why = at("0.0.0.0:0", SERVING).expect_err("a missing certificate");
    assert!(why.contains("the member's https certificate"), "{why}");

    let no_cert = "plugins.security.ssl.http.enabled: true\n\
                   plugins.security.ssl.http.pemtrustedcas_filepath: root-ca.pem\n";
    let why = at("0.0.0.0:0", no_cert).expect_err("off loopback without a certificate");
    assert!(why.contains("off loopback"), "{why}");
    assert_eq!(at("127.0.0.1:0", no_cert), Ok(()));
}

#[test]
fn an_http2_client_gets_the_members_answer_over_its_https_listener() {
    use super::super::super::committed::Committed;
    let (cas, cert, key) = member_pems();
    let dir = oss_testkit::TempDir::new("stock-https-h2");
    std::fs::write(dir.path().join("root-ca.pem"), &cas).unwrap();
    std::fs::write(dir.path().join("member.pem"), cert).unwrap();
    std::fs::write(dir.path().join("member-key.pem"), key).unwrap();
    let settings = member_settings(dir.path(), "0.0.0.0:0", SERVING);
    let listening = super::super::listen::serve(
        &settings,
        Arc::new(Committed::default()),
        "me",
        Arc::new(Silent),
        None,
    )
    .unwrap()
    .expect("listening");
    let port = listening.address().port();

    let mut roots = rustls::RootCertStore::empty();
    for ca in rustls::pki_types::CertificateDer::pem_slice_iter(cas.as_bytes()) {
        roots.add(ca.unwrap()).unwrap();
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut client = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    client.alpn_protocols = vec![b"h2".to_vec()];
    let connector = tokio_rustls::TlsConnector::from(Arc::new(client));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (status, body) = runtime.block_on(async {
        let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let name = rustls::pki_types::ServerName::try_from("127.0.0.1").unwrap();
        let tls = connector.connect(name, tcp).await.expect("tls");
        assert_eq!(tls.get_ref().1.alpn_protocol(), Some(b"h2".as_slice()));
        let (send, connection) = h2::client::handshake(tls).await.expect("h2");
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let mut send = send.ready().await.unwrap();
        let request = http::Request::get(format!(
            "https://127.0.0.1:{port}/_cluster/health?local=true"
        ))
        .body(())
        .unwrap();
        let (answer, _) = send.send_request(request, true).unwrap();
        let answer = answer.await.expect("an answer over HTTP/2");
        let status = answer.status().as_u16();
        let mut stream = answer.into_body();
        let mut body = Vec::new();
        while let Some(chunk) = stream.data().await {
            let chunk = chunk.unwrap();
            let _ = stream.flow_control().release_capacity(chunk.len());
            body.extend_from_slice(&chunk);
        }
        (status, String::from_utf8(body).unwrap())
    });
    // The same answer the HTTP/1.1 client gets: off loopback, before the Java
    // nodes said they run no security plugin, a local read is refused.
    assert_eq!(status, 503);
    assert!(body.contains("security plugin"), "{body}");
}
