//! Mutual TLS to a plugin reached over TCP: the plugin's certificate must
//! chain to the CA the policy names and carry the name it gives, and the node
//! presents its own certificate. TLS 1.3 only, ALPN `h2`.

use std::sync::Arc;

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;

/// The most bytes of one PEM input: a CA bundle, a certificate chain or a key.
pub const MAX_PEM_BYTES: usize = 64 * 1024;

/// Why the TLS settings of a plugin are unusable; the text says which input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TlsError(pub &'static str);

impl std::fmt::Display for TlsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for TlsError {}

/// The client side of mutual TLS to one plugin, built once at start.
#[derive(Clone)]
pub struct Tls {
    pub(crate) connector: TlsConnector,
    pub(crate) server_name: ServerName<'static>,
}

impl std::fmt::Debug for Tls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tls")
            .field("server_name", &self.server_name)
            .finish_non_exhaustive()
    }
}

impl Tls {
    /// Settings from PEM: `ca` the certificates a plugin's must chain to,
    /// `cert` and `key` what the node presents, `server_name` the name the
    /// plugin's certificate must carry.
    ///
    /// # Errors
    ///
    /// [`TlsError`]: an input is over [`MAX_PEM_BYTES`], holds no
    /// certificate or key, or the key does not match the certificate.
    pub fn from_pem(
        ca: &[u8],
        cert: &[u8],
        key: &[u8],
        server_name: &str,
    ) -> Result<Self, TlsError> {
        if [ca, cert, key].iter().any(|p| p.len() > MAX_PEM_BYTES) {
            return Err(TlsError("a PEM input is over 64 KiB"));
        }
        let mut roots = RootCertStore::empty();
        for der in CertificateDer::pem_slice_iter(ca) {
            let der = der.map_err(|_| TlsError("the CA is not PEM"))?;
            roots
                .add(der)
                .map_err(|_| TlsError("the CA holds a certificate that cannot be used"))?;
        }
        if roots.is_empty() {
            return Err(TlsError("the CA holds no certificate"));
        }
        let chain = CertificateDer::pem_slice_iter(cert)
            .collect::<Result<Vec<_>, _>>() // ALLOC: start-time parse, bounded by MAX_PEM_BYTES.
            .map_err(|_| TlsError("the certificate is not PEM"))?;
        if chain.is_empty() {
            return Err(TlsError("the certificate file holds no certificate"));
        }
        let key = PrivateKeyDer::from_pem_slice(key)
            .map_err(|_| TlsError("the key is not a PEM private key"))?;
        let server_name = ServerName::try_from(server_name.to_owned()) // ALLOC: start-time, one name.
            .map_err(|_| TlsError("the server name is not a DNS name or an IP address"))?;
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|_| TlsError("TLS 1.3 is not available"))?
            .with_root_certificates(roots)
            .with_client_auth_cert(chain, key)
            .map_err(|_| TlsError("the key does not match the certificate"))?;
        config.alpn_protocols = vec![b"h2".to_vec()]; // ALLOC: start-time, one protocol.
        Ok(Self {
            connector: TlsConnector::from(Arc::new(config)),
            server_name,
        })
    }
}
