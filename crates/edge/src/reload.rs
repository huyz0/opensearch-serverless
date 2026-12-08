//! Re-reading the edge's certificate, key and client-CA files on request, as stock's
//! `PUT api/ssl/http/reloadcerts` does
//! ([ADR 0145](../../../docs/adr/0145-certificate-info-reload-and-upgrade-check.md)).
//!
//! A reload builds every new setting before it replaces any: the TCP acceptor, the HTTP/3 server
//! settings and the certificate view change together, or not at all. Reloads are serialised.
//! A handshake already started finishes on the settings it began with, and an open connection
//! keeps its own.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use rustls::pki_types::CertificateDer;
use x509_parser::prelude::{FromDer, X509Certificate};

use crate::cert_info::{CertInfo, of_ders};
use crate::serve::Tls;
use crate::stream::Shared;
use crate::tls::Material;

/// What a reload did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The files hold what is loaded: nothing was replaced.
    Unchanged,
    /// The listeners now serve `new`, in place of `old`.
    Updated {
        /// The certificates served before, client-CA certificates first.
        old: Arc<[CertInfo]>,
        /// The certificates served now.
        new: Arc<[CertInfo]>,
    },
}

/// The DER of what is loaded, to tell an unchanged file from a new one.
struct Loaded {
    chain: Vec<CertificateDer<'static>>,
    client_ca: Option<Vec<CertificateDer<'static>>>,
}

/// Reloads the edge's TLS material from its files.
pub struct Reloader {
    cert: PathBuf,
    key: PathBuf,
    client_ca: Option<PathBuf>,
    tcp: Option<Tls>,
    quic: Option<(quinn::Endpoint, Arc<Shared>)>,
    loaded: Mutex<Loaded>,
    view: RwLock<Arc<[CertInfo]>>,
}

impl std::fmt::Debug for Reloader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reloader")
            .field("cert", &self.cert)
            .finish_non_exhaustive()
    }
}

/// Refuses a chain any certificate of which is not valid now, as stock does.
fn valid_now(chain: &[CertificateDer<'_>]) -> Result<(), String> {
    for der in chain {
        let (_, cert) = X509Certificate::from_der(der.as_ref())
            // ALLOC: error text, on a refused reload.
            .map_err(|e| format!("a certificate does not parse: {e}"))?;
        if !cert.validity().is_valid() {
            // ALLOC: error text, on a refused reload.
            return Err(format!(
                "the certificate {} is not valid now",
                cert.subject()
            ));
        }
    }
    Ok(())
}

/// The subject DN, issuer DN and SANs of each key-material certificate, sorted.
fn names(view: &[CertInfo]) -> Vec<(Option<&str>, Option<&str>, &str)> {
    let mut out: Vec<_> = view
        .iter()
        .filter(|c| c.has_private_key)
        .map(|c| {
            (
                c.subject_dn.as_deref(),
                c.issuer_dn.as_deref(),
                c.san.as_str(),
            )
        })
        // ALLOC: one entry a certificate of the chain, on a reload.
        .collect();
    out.sort_unstable();
    out
}

impl Reloader {
    /// A reloader of the files the edge loaded `material` from, replacing the TCP listeners'
    /// `tcp` acceptor and the HTTP/3 `quic` endpoint's settings.
    pub(crate) fn new(
        (cert, key, client_ca): (PathBuf, PathBuf, Option<PathBuf>),
        material: &Material,
        tcp: Option<Tls>,
        quic: Option<(quinn::Endpoint, Arc<Shared>)>,
    ) -> Result<Self, String> {
        let view = of_ders(&material.chain, material.client_ca.as_deref())
            // ALLOC: error text, at start only.
            .ok_or_else(|| "an edge certificate does not parse".to_owned())?;
        Ok(Self {
            cert,
            key,
            client_ca,
            tcp,
            quic,
            loaded: Mutex::new(Loaded {
                chain: material.chain.clone(),
                client_ca: material.client_ca.clone(),
            }),
            view: RwLock::new(view.into()),
        })
    }

    /// The certificates served now, client-CA certificates first.
    #[must_use]
    pub fn certificates(&self) -> Arc<[CertInfo]> {
        Arc::clone(&self.view.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Re-reads the files and, when they changed and pass the checks, serves them. With
    /// `same_names`, a chain whose subject DNs, issuer DNs or SANs differ from the loaded one is
    /// refused.
    ///
    /// # Errors
    ///
    /// Why the files were refused; every listener then keeps what it served.
    pub fn reload(&self, same_names: bool) -> Result<Outcome, String> {
        let mut loaded = self.loaded.lock().unwrap_or_else(PoisonError::into_inner);
        let material = Material::load(&self.cert, &self.key, self.client_ca.as_deref())?;
        if material.chain == loaded.chain && material.client_ca == loaded.client_ca {
            return Ok(Outcome::Unchanged);
        }
        // A client-CA rotation alone leaves the key material as it is: only new key material is
        // checked for its dates and names, as stock checks it.
        let chain_changed = material.chain != loaded.chain;
        if chain_changed {
            valid_now(&material.chain)?;
        }
        let new: Arc<[CertInfo]> = of_ders(&material.chain, material.client_ca.as_deref())
            // ALLOC: error text, on a refused reload.
            .ok_or_else(|| "a new certificate does not parse".to_owned())?
            .into();
        let old = self.certificates();
        if same_names && chain_changed && names(&old) != names(&new) {
            const DIFFER: &str =
                "the new certificates' subject DNs, issuer DNs or SANs differ from the loaded ones";
            // ALLOC: a fixed message, on a refused reload.
            return Err(DIFFER.to_owned());
        }
        let acceptor = self.tcp.as_ref().map(|_| material.acceptor()).transpose()?;
        let quic = self.quic.as_ref().map(|_| material.quic()).transpose()?;
        // Everything is built: nothing below can fail.
        if let (Some(tcp), Some(acceptor)) = (&self.tcp, acceptor) {
            *tcp.write().unwrap_or_else(PoisonError::into_inner) = acceptor;
        }
        if let (Some((endpoint, shared)), Some(crypto)) = (&self.quic, quic) {
            endpoint.set_server_config(Some(crate::quic::server_config(crypto, shared)));
        }
        *self.view.write().unwrap_or_else(PoisonError::into_inner) = Arc::clone(&new);
        *loaded = Loaded {
            chain: material.chain,
            client_ca: material.client_ca,
        };
        Ok(Outcome::Updated { old, new })
    }
}
