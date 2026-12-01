//! The TLS server settings: a certificate chain and key from PEM files, ALPN `h2` then `http/1.1`.

use std::path::Path;
use std::sync::Arc;

use rustls::ServerConfig;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::TlsAcceptor;

/// Builds the acceptor. TLS 1.2 and 1.3 only; the key is read once and never logged.
pub(crate) fn acceptor(
    cert: &Path,
    key: &Path,
    client_ca: Option<&Path>,
) -> Result<TlsAcceptor, String> {
    let (chain, key) = load(cert, key)?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        // ALLOC: start-time certificate parse, once, bounded by the PEM file.
        .map_err(|e| format!("edge tls versions: {e}"))?;
    let builder = match client_ca {
        Some(ca) => builder.with_client_cert_verifier(client_verifier(ca)?),
        None => builder.with_no_client_auth(),
    };
    let mut config = builder
        .with_single_cert(chain, key)
        // ALLOC: start-time certificate parse, once, bounded by the PEM file.
        .map_err(|e| format!("edge certificate and key do not match or are unusable: {e}"))?;
    // ALLOC: start-time certificate parse, once, bounded by the PEM file.
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(config)))
}

/// The QUIC crypto settings: TLS 1.3 only, ALPN `h3`, and no early data, so a replayed request
/// is never accepted.
pub(crate) fn quic(
    cert: &Path,
    key: &Path,
) -> Result<quinn::crypto::rustls::QuicServerConfig, String> {
    let (chain, key) = load(cert, key)?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        // ALLOC: start-time certificate parse, once, bounded by the PEM file.
        .map_err(|e| format!("edge tls versions: {e}"))?
        .with_no_client_auth()
        .with_single_cert(chain, key)
        // ALLOC: start-time certificate parse, once, bounded by the PEM file.
        .map_err(|e| format!("edge certificate and key do not match or are unusable: {e}"))?;
    config.max_early_data_size = 0;
    // ALLOC: start-time certificate parse, once, bounded by the PEM file.
    config.alpn_protocols = vec![b"h3".to_vec()];
    quinn::crypto::rustls::QuicServerConfig::try_from(Arc::new(config))
        // ALLOC: start-time certificate parse, once, bounded by the PEM file.
        .map_err(|e| format!("edge quic tls settings: {e}"))
}

/// Verifies a presented client certificate against the CA file, and lets a client with none connect.
fn client_verifier(
    ca: &Path,
) -> Result<Arc<dyn rustls::server::danger::ClientCertVerifier>, String> {
    let mut roots = rustls::RootCertStore::empty();
    for cert in CertificateDer::pem_file_iter(ca)
        // ALLOC: start-time certificate parse, once, bounded by the PEM file.
        .map_err(|e| format!("edge client_ca {}: {e}", ca.display()))?
    {
        // ALLOC: start-time certificate parse, once, bounded by the PEM file.
        let cert = cert.map_err(|e| format!("edge client_ca {}: {e}", ca.display()))?;
        roots
            .add(cert)
            // ALLOC: start-time certificate parse, once, bounded by the PEM file.
            .map_err(|e| format!("edge client_ca {}: {e}", ca.display()))?;
    }
    if roots.is_empty() {
        // ALLOC: start-time certificate parse, once, bounded by the PEM file.
        return Err(format!(
            "edge client_ca {} holds no certificate",
            ca.display()
        ));
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    rustls::server::WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider)
        .allow_unauthenticated()
        .build()
        // ALLOC: start-time certificate parse, once, bounded by the PEM file.
        .map_err(|e| format!("edge client_ca verifier: {e}"))
}

fn load(
    cert: &Path,
    key: &Path,
) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>), String> {
    let chain = CertificateDer::pem_file_iter(cert)
        // ALLOC: start-time certificate parse, once, bounded by the PEM file.
        .map_err(|e| format!("edge certificate {}: {e}", cert.display()))?
        .collect::<Result<Vec<_>, _>>()
        // ALLOC: start-time certificate parse, once, bounded by the PEM file.
        .map_err(|e| format!("edge certificate {}: {e}", cert.display()))?;
    if chain.is_empty() {
        // ALLOC: start-time certificate parse, once, bounded by the PEM file.
        return Err(format!(
            "edge certificate {} holds no certificate",
            cert.display()
        ));
    }
    let key = PrivateKeyDer::from_pem_file(key)
        // ALLOC: start-time certificate parse, once, bounded by the PEM file.
        .map_err(|e| format!("edge key {}: {e}", key.display()))?;
    Ok((chain, key))
}
