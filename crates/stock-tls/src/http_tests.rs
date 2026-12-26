//! The client side of a member's HTTPS to a Java node.

use std::sync::Arc;

use rustls::crypto::ring;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::{ClientConnection, ServerConfig, ServerConnection};

use crate::test_certs::{Ca, Leaf};

fn server(ca: &Ca, leaf: &Leaf) -> Arc<ServerConfig> {
    let chain = CertificateDer::pem_slice_iter(leaf.certificate.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let key = PrivateKeyDer::from_pem_slice(leaf.key.as_bytes()).unwrap();
    // Asks for a certificate, as the plugin's OPTIONAL client auth does.
    let roots = {
        let mut roots = rustls::RootCertStore::empty();
        for cert in CertificateDer::pem_slice_iter(ca.pem.as_bytes()) {
            roots.add(cert.unwrap()).unwrap();
        }
        Arc::new(roots)
    };
    let clients = rustls::server::WebPkiClientVerifier::builder_with_provider(
        roots,
        Arc::new(ring::default_provider()),
    )
    .allow_unauthenticated()
    .build()
    .unwrap();
    Arc::new(
        ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_client_cert_verifier(clients)
            .with_single_cert(chain, key)
            .unwrap(),
    )
}

/// The handshake's outcome, and whether the server saw a client certificate.
fn handshake(ca: &Ca, leaf: &Leaf, verify_hostname: bool) -> Result<bool, rustls::Error> {
    let client = super::http_client(ca.pem.as_bytes(), verify_hostname).unwrap();
    let mut c = ClientConnection::new(client, ServerName::try_from("127.0.0.1").unwrap()).unwrap();
    let mut s = ServerConnection::new(server(ca, leaf)).unwrap();
    for _ in 0..10 {
        let mut wire = Vec::new();
        while c.wants_write() {
            c.write_tls(&mut wire).unwrap();
        }
        s.read_tls(&mut wire.as_slice()).unwrap();
        s.process_new_packets()?;
        let mut back = Vec::new();
        while s.wants_write() {
            s.write_tls(&mut back).unwrap();
        }
        c.read_tls(&mut back.as_slice()).unwrap();
        c.process_new_packets()?;
        if !c.is_handshaking() && !s.is_handshaking() {
            return Ok(s.peer_certificates().is_some());
        }
    }
    panic!("the handshake did not end");
}

#[test]
fn a_node_certificate_chaining_to_the_cas_and_naming_the_address_is_taken_with_no_client_cert() {
    let ca = Ca::new("http-ca");
    let leaf = ca.leaf("stock-0", "rig", true);
    assert!(!handshake(&ca, &leaf, true).unwrap());
}

#[test]
fn a_certificate_naming_another_host_is_taken_only_with_hostname_verification_off() {
    let ca = Ca::new("http-ca");
    let leaf = ca.leaf("stock-0", "rig", false);
    assert!(handshake(&ca, &leaf, true).is_err());
    assert!(!handshake(&ca, &leaf, false).unwrap());
}

#[test]
fn a_certificate_from_another_ca_is_refused_either_way() {
    let ca = Ca::new("http-ca");
    let other = Ca::new("other-ca");
    let leaf = other.leaf("stock-0", "rig", true);
    assert!(handshake(&ca, &leaf, true).is_err());
    assert!(handshake(&ca, &leaf, false).is_err());
}

#[test]
fn cas_that_do_not_read_are_named() {
    let error = super::http_client(b"no pem here", true).unwrap_err();
    assert!(error.contains("pemtrustedcas_filepath"), "{error}");
}
