//! A plugin reached over TCP with mutual TLS (docs/specs/plugin-system):
//! it answers when each side trusts the other, and a call is refused as
//! unreachable when the plugin's name, its CA or the node's certificate is
//! wrong. Settings that cannot be used are refused before any connection.

mod support;

use std::sync::atomic::Ordering;
use std::time::Duration;

use oss_ext::FailureKind;
use oss_ext_grpc::{GrpcClient, MAX_PEM_BYTES, Tls, TlsError};
use support::{Behaviour, Pki, TlsServer};

const DEADLINE: Duration = Duration::from_secs(2);

#[test]
fn a_plugin_over_mutual_tls_answers_describe_and_a_call() {
    let pki = Pki::new();
    let server = TlsServer::start(Behaviour::Answer, &pki);
    let client = GrpcClient::tcp(server.addr, pki.client("plugin.test"), DEADLINE);
    assert_eq!(client.describe(), Ok(br#"{"id":"test"}"#.to_vec()));
    assert_eq!(
        client.call("rest", b"hello", 64),
        Ok(b"rest:hello".to_vec())
    );
    assert_eq!(
        server.connections.load(Ordering::SeqCst),
        1,
        "one connection for both calls"
    );
}

#[test]
fn an_idle_tcp_client_opens_no_connection() {
    let pki = Pki::new();
    let server = TlsServer::start(Behaviour::Answer, &pki);
    let _client = GrpcClient::tcp(server.addr, pki.client("plugin.test"), DEADLINE);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(server.connections.load(Ordering::SeqCst), 0);
}

#[test]
fn a_plugin_whose_certificate_has_another_name_is_unreachable() {
    let pki = Pki::new();
    let server = TlsServer::start(Behaviour::Answer, &pki);
    let client = GrpcClient::tcp(server.addr, pki.client("other.test"), DEADLINE);
    let e = client.call("rest", b"hello", 64).unwrap_err();
    assert_eq!(e.kind(), FailureKind::Unavailable);
    assert_eq!(e.http_status(), 503);
}

#[test]
fn a_plugin_signed_by_another_ca_is_unreachable() {
    let (pki, other) = (Pki::new(), Pki::new());
    let server = TlsServer::start(Behaviour::Answer, &pki);
    // The node trusts only `other`'s CA, so the plugin's certificate fails.
    let client = GrpcClient::tcp(server.addr, other.client("plugin.test"), DEADLINE);
    let e = client.call("rest", b"hello", 64).unwrap_err();
    assert_eq!(e.kind(), FailureKind::Unavailable);
}

#[test]
fn a_node_whose_certificate_the_plugin_does_not_trust_is_refused() {
    let (pki, other) = (Pki::new(), Pki::new());
    let server = TlsServer::start(Behaviour::Answer, &pki);
    // The node trusts the plugin's CA but presents a certificate of another.
    let tls = Tls::from_pem(
        pki.ca.as_bytes(),
        other.client_cert.as_bytes(),
        other.client_key.as_bytes(),
        "plugin.test",
    )
    .expect("settings");
    let client = GrpcClient::tcp(server.addr, tls, DEADLINE);
    assert!(client.call("rest", b"hello", 64).is_err());
    let deadline = std::time::Instant::now() + DEADLINE;
    while server.refused.load(Ordering::SeqCst) == 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        server.refused.load(Ordering::SeqCst),
        1,
        "the plugin refused the handshake"
    );
}

#[test]
fn nothing_listening_on_the_address_is_unreachable() {
    let pki = Pki::new();
    let free = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = free.local_addr().expect("addr");
    drop(free);
    let client = GrpcClient::tcp(addr, pki.client("plugin.test"), DEADLINE);
    assert_eq!(
        client.call("rest", b"", 8).unwrap_err().kind(),
        FailureKind::Unavailable
    );
}

#[test]
fn unusable_settings_are_refused_with_the_input_they_name() {
    let pki = Pki::new();
    let (ca, cert, key) = (
        pki.ca.as_bytes(),
        pki.client_cert.as_bytes(),
        pki.client_key.as_bytes(),
    );
    let err = |ca: &[u8], cert: &[u8], key: &[u8], name: &str| {
        Tls::from_pem(ca, cert, key, name).unwrap_err()
    };
    assert_eq!(
        err(b"", cert, key, "plugin.test"),
        TlsError("the CA holds no certificate")
    );
    assert_eq!(
        err(ca, b"", key, "plugin.test"),
        TlsError("the certificate file holds no certificate")
    );
    assert_eq!(
        err(ca, cert, b"", "plugin.test"),
        TlsError("the key is not a PEM private key")
    );
    assert_eq!(
        err(ca, cert, key, "not a name!"),
        TlsError("the server name is not a DNS name or an IP address")
    );
    let other = Pki::new();
    assert_eq!(
        err(ca, cert, other.client_key.as_bytes(), "plugin.test"),
        TlsError("the key does not match the certificate")
    );
    let big = vec![b' '; MAX_PEM_BYTES + 1];
    for (a, b, c) in [
        (&big[..], cert, key),
        (ca, &big[..], key),
        (ca, cert, &big[..]),
    ] {
        assert_eq!(
            err(a, b, c, "plugin.test"),
            TlsError("a PEM input is over 64 KiB")
        );
    }
    let exact = [ca, &vec![b'\n'; MAX_PEM_BYTES - ca.len()][..]].concat();
    assert!(
        Tls::from_pem(&exact, cert, key, "plugin.test").is_ok(),
        "exactly the ceiling is taken"
    );
    assert_eq!(
        err(
            b"-----BEGIN CERTIFICATE-----\n!!\n-----END CERTIFICATE-----\n",
            cert,
            key,
            "plugin.test"
        ),
        TlsError("the CA is not PEM")
    );
    assert_eq!(TlsError("x").to_string(), "x");
    assert_eq!(
        MAX_PEM_BYTES,
        64 * 1024,
        "a CA bundle of a few hundred certificates fits"
    );
    let debug = format!("{:?}", pki.client("plugin.test"));
    assert!(
        debug.contains("plugin.test") && !debug.contains("PRIVATE"),
        "{debug}"
    );
}
