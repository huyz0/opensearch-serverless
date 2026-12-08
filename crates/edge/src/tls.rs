//! The TLS server settings: a certificate chain and key from PEM files, ALPN `h2` then `http/1.1`.

use std::io::Read as _;
use std::path::Path;
use std::sync::Arc;

use rustls::ServerConfig;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::TlsAcceptor;

/// The most bytes of one certificate, key or CA file.
pub(crate) const MAX_FILE: u64 = 1 << 20;

/// The material the files hold: the chain, its key and the client-CA certificates.
pub(crate) struct Material {
    /// The key material's chain, leaf first.
    pub(crate) chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
    /// The client-CA certificates, when client certificates are verified.
    pub(crate) client_ca: Option<Vec<CertificateDer<'static>>>,
}

/// Reads `path`, refusing one past [`MAX_FILE`]; the key is read once and never logged.
// `take` bounds the read to MAX_FILE + 1 bytes, read only at start and on a reload.
#[allow(clippy::disallowed_methods)]
fn read(path: &Path, what: &str) -> Result<Vec<u8>, String> {
    let file = std::fs::File::open(path)
        // ALLOC: error text, at a load only.
        .map_err(|e| format!("edge {what} {}: {e}", path.display()))?;
    // ALLOC: one file, at most MAX_FILE, at a load only.
    let mut bytes = Vec::new();
    file.take(MAX_FILE.saturating_add(1))
        .read_to_end(&mut bytes)
        // ALLOC: error text, at a load only.
        .map_err(|e| format!("edge {what} {}: {e}", path.display()))?;
    if bytes.len() as u64 > MAX_FILE {
        // ALLOC: error text, at a load only.
        return Err(format!(
            "edge {what} {} is larger than {MAX_FILE} bytes",
            path.display()
        ));
    }
    Ok(bytes)
}

fn certificates(path: &Path, what: &str) -> Result<Vec<CertificateDer<'static>>, String> {
    let bytes = read(path, what)?;
    let certs = CertificateDer::pem_slice_iter(&bytes)
        .collect::<Result<Vec<_>, _>>()
        // ALLOC: error text, at a load only.
        .map_err(|e| format!("edge {what} {}: {e}", path.display()))?;
    if certs.is_empty() {
        // ALLOC: error text, at a load only.
        return Err(format!(
            "edge {what} {} holds no certificate",
            path.display()
        ));
    }
    Ok(certs)
}

impl Material {
    /// Reads the certificate, key and client-CA files.
    pub(crate) fn load(cert: &Path, key: &Path, client_ca: Option<&Path>) -> Result<Self, String> {
        let chain = certificates(cert, "certificate")?;
        let key_bytes = read(key, "key")?;
        let key = PrivateKeyDer::from_pem_slice(&key_bytes)
            // ALLOC: error text, at a load only.
            .map_err(|e| format!("edge key {}: {e}", key.display()))?;
        let client_ca = client_ca
            .map(|ca| certificates(ca, "client_ca"))
            .transpose()?;
        Ok(Self {
            chain,
            key,
            client_ca,
        })
    }

    /// The TCP acceptor. TLS 1.2 and 1.3 only; a fresh session cache, so a resumption never
    /// carries other material.
    pub(crate) fn acceptor(&self) -> Result<TlsAcceptor, String> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let builder = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            // ALLOC: error text, at a load only.
            .map_err(|e| format!("edge tls versions: {e}"))?;
        let builder = match &self.client_ca {
            Some(ca) => builder.with_client_cert_verifier(client_verifier(ca)?),
            None => builder.with_no_client_auth(),
        };
        let mut config = builder
            .with_single_cert(self.chain.clone(), self.key.clone_key())
            // ALLOC: error text, at a load only.
            .map_err(|e| format!("edge certificate and key do not match or are unusable: {e}"))?;
        // ALLOC: two protocol names, at a load only.
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Ok(TlsAcceptor::from(Arc::new(config)))
    }

    /// The QUIC crypto settings: TLS 1.3 only, ALPN `h3`, and no early data, so a replayed
    /// request is never accepted.
    pub(crate) fn quic(&self) -> Result<quinn::crypto::rustls::QuicServerConfig, String> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            // ALLOC: error text, at a load only.
            .map_err(|e| format!("edge tls versions: {e}"))?
            .with_no_client_auth()
            .with_single_cert(self.chain.clone(), self.key.clone_key())
            // ALLOC: error text, at a load only.
            .map_err(|e| format!("edge certificate and key do not match or are unusable: {e}"))?;
        config.max_early_data_size = 0;
        // ALLOC: one protocol name, at a load only.
        config.alpn_protocols = vec![b"h3".to_vec()];
        quinn::crypto::rustls::QuicServerConfig::try_from(Arc::new(config))
            // ALLOC: error text, at a load only.
            .map_err(|e| format!("edge quic tls settings: {e}"))
    }
}

/// Verifies a presented client certificate against the CA certificates, and lets a client with
/// none connect.
fn client_verifier(
    ca: &[CertificateDer<'static>],
) -> Result<Arc<dyn rustls::server::danger::ClientCertVerifier>, String> {
    let mut roots = rustls::RootCertStore::empty();
    for cert in ca {
        roots
            .add(cert.clone())
            // ALLOC: error text, at a load only.
            .map_err(|e| format!("edge client_ca: {e}"))?;
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    rustls::server::WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider)
        .allow_unauthenticated()
        .build()
        // ALLOC: error text, at a load only.
        .map_err(|e| format!("edge client_ca verifier: {e}"))
}
