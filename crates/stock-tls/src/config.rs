//! The member's certificate, key and trusted CAs, read from the PEM files the plugin's
//! `plugins.security.ssl.transport.pem*_filepath` settings name, built into rustls's server and
//! client configurations. The server asks every peer for a certificate signed by a trusted CA;
//! the client checks the server's against the peer's address unless hostname verification is
//! off, as the plugin's `enforce_hostname_verification` does.

use std::sync::Arc;

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, ring};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::server::WebPkiClientVerifier;
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, ServerConfig};

/// The PEM contents a member's TLS is built from. Its `Debug` never shows the key.
#[derive(Clone)]
pub struct Pems {
    /// The node certificate chain, leaf first.
    pub certificate: Vec<u8>,
    /// The node's unencrypted private key.
    pub key: Vec<u8>,
    /// The CAs a peer's certificate must chain to.
    pub trusted_cas: Vec<u8>,
}

impl std::fmt::Debug for Pems {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pems")
            .field("certificate_bytes", &self.certificate.len())
            .field("key", &"(hidden)")
            .field("trusted_cas_bytes", &self.trusted_cas.len())
            .finish()
    }
}

/// Both configurations of one member.
pub(crate) struct Configs {
    pub(crate) server: Arc<ServerConfig>,
    pub(crate) client: Arc<ClientConfig>,
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(ring::default_provider())
}

/// Builds both configurations.
pub(crate) fn build(pems: &Pems, verify_hostname: bool) -> Result<Configs, String> {
    let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(&pems.certificate)
        .collect::<Result<_, _>>()
        .map_err(|e| format!("the transport certificate (pemcert_filepath) is not PEM: {e}"))?;
    if chain.is_empty() {
        return Err("the transport certificate (pemcert_filepath) holds no certificate".into());
    }
    let key = PrivateKeyDer::from_pem_slice(&pems.key).map_err(|e| {
        format!(
            "the transport key (pemkey_filepath) is not an unencrypted PEM key: {e}; an \
             encrypted key (pemkey_password) is not supported"
        )
    })?;
    let roots = roots(&pems.trusted_cas)?;
    let clients = WebPkiClientVerifier::builder_with_provider(Arc::clone(&roots), provider())
        .build()
        .map_err(|e| format!("the trusted CAs cannot check a peer: {e}"))?;
    let server = ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_client_cert_verifier(clients)
        .with_single_cert(chain.clone(), key.clone_key())
        .map_err(|e| format!("the transport certificate and key do not pair: {e}"))?;
    let client = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(server_check(roots, verify_hostname)?)
        .with_client_auth_cert(chain, key)
        .map_err(|e| format!("the transport certificate and key do not pair: {e}"))?;
    Ok(Configs {
        server: Arc::new(server),
        client: Arc::new(client),
    })
}

/// The client configuration for a node's HTTPS: the server checked against `trusted_cas`, and
/// its name too unless `verify_hostname` is off; no certificate presented, so the plugin sees
/// the credentials of the request and never a node's.
pub(crate) fn http_client(
    trusted_cas: &[u8],
    verify_hostname: bool,
) -> Result<Arc<ClientConfig>, String> {
    let client = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(server_check(roots(trusted_cas)?, verify_hostname)?)
        .with_no_client_auth();
    Ok(Arc::new(client))
}

/// The CAs a peer's certificate must chain to.
fn roots(trusted_cas: &[u8]) -> Result<Arc<RootCertStore>, String> {
    let mut roots = RootCertStore::empty();
    for ca in CertificateDer::pem_slice_iter(trusted_cas) {
        let ca =
            ca.map_err(|e| format!("the trusted CAs (pemtrustedcas_filepath) are not PEM: {e}"))?;
        roots
            .add(ca)
            .map_err(|e| format!("a trusted CA (pemtrustedcas_filepath) is refused: {e}"))?;
    }
    if roots.is_empty() {
        return Err("the trusted CAs (pemtrustedcas_filepath) hold no certificate".into());
    }
    Ok(Arc::new(roots))
}

/// A server's check: its chain, and its name unless `verify_hostname` is off.
fn server_check(
    roots: Arc<RootCertStore>,
    verify_hostname: bool,
) -> Result<Arc<dyn ServerCertVerifier>, String> {
    let servers = WebPkiServerVerifier::builder_with_provider(roots, provider())
        .build()
        .map_err(|e| format!("the trusted CAs cannot check a peer: {e}"))?;
    Ok(if verify_hostname {
        servers
    } else {
        Arc::new(AnyName(servers))
    })
}

/// The server check with hostname verification off: a certificate valid in every way but its
/// names is accepted.
#[derive(Debug)]
struct AnyName(Arc<WebPkiServerVerifier>);

impl ServerCertVerifier for AnyName {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match self
            .0
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
        {
            Err(rustls::Error::InvalidCertificate(
                CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
            )) => Ok(ServerCertVerified::assertion()),
            other => other,
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}
