//! The node's edge certificates as the security plugin's certificate APIs show them
//! ([ADR 0145](../../../docs/adr/0145-certificate-info-reload-and-upgrade-check.md)): an
//! in-memory view set when the edge loads its material, rendered for
//! `GET api/certificates` (every node, over the transport) and `GET api/ssl/certs` (this node).
//! Nothing here reads a file or the store.

use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use oss_doc::mapping::json::write_str;
use oss_transport::actions::security_certs::{CertType, read_answer, write_answer};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};

mod fanout;
mod reload;

pub use fanout::{CertForwarder, CertSend};
pub use reload::{CertReload, Leaf, Reloaded};

/// One certificate, each value already printed as stock's Java prints it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertEntry {
    /// The subject DN, `None` when it cannot be printed.
    pub subject_dn: Option<String>,
    /// The issuer DN, `None` when it cannot be printed.
    pub issuer_dn: Option<String>,
    /// The subject alternative names, `""` when there are none.
    pub san: String,
    /// The serial number in decimal.
    pub serial_number: String,
    /// The first moment the certificate is valid.
    pub not_before: String,
    /// The last moment the certificate is valid.
    pub not_after: String,
    /// Whether the node holds the certificate's private key: false for a client-CA certificate.
    pub has_private_key: bool,
}

/// This node's certificates and the way to ask the others for theirs.
pub struct Certificates {
    node_id: String,
    cluster: String,
    /// The HTTP listener's certificates, client-CA certificates first; `None` without edge TLS.
    http: RwLock<Option<Arc<[CertEntry]>>>,
    forward: OnceLock<Arc<dyn CertSend>>,
    reload: OnceLock<Arc<dyn CertReload>>,
    /// Held across a reload and its view update, so overlapping reloads list what is served.
    reloading: std::sync::Mutex<()>,
    /// What a listing reserves its answers from; none outside a booted node.
    budget: Option<oss_mem::MemoryBudget>,
}

impl std::fmt::Debug for Certificates {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Certificates")
            .field("node_id", &self.node_id)
            .field("http", &self.http())
            .finish_non_exhaustive()
    }
}

fn opt_str(out: &mut String, value: Option<&str>) {
    match value {
        Some(v) => write_str(out, v),
        None => out.push_str("null"),
    }
}

impl Certificates {
    /// A view for node `node_id` of cluster `cluster`, holding nothing until the edge loads.
    #[must_use]
    pub fn new(node_id: &str, cluster: &str) -> Self {
        Self {
            // ALLOC: two short names, once at start.
            node_id: node_id.to_owned(),
            // ALLOC: two short names, once at start.
            cluster: cluster.to_owned(),
            http: RwLock::new(None),
            forward: OnceLock::new(),
            reload: OnceLock::new(),
            reloading: std::sync::Mutex::new(()),
            budget: None,
        }
    }

    /// The node these certificates belong to.
    #[must_use]
    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    /// The view, a listing reserving its answers from `budget`'s request-body pool.
    #[must_use]
    pub fn with_budget(mut self, budget: oss_mem::MemoryBudget) -> Self {
        self.budget = Some(budget);
        self
    }

    /// Sets the HTTP listener's certificates, client-CA certificates first.
    pub fn set_http(&self, entries: Vec<CertEntry>) {
        *self.http.write().unwrap_or_else(PoisonError::into_inner) = Some(entries.into());
    }

    /// The HTTP listener's certificates, `None` without edge TLS.
    #[must_use]
    pub fn http(&self) -> Option<Arc<[CertEntry]>> {
        self.http
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Sends calls for other nodes' certificates through `forward`; set once.
    pub fn set_forward(&self, forward: Arc<dyn CertSend>) {
        let _ = self.forward.set(forward);
    }

    /// This node's `certificates` object for `cert_type`: each asked type's list, `http` from
    /// the edge and the transport ones empty, since the node transport has no TLS.
    #[must_use]
    pub fn local_body(&self, cert_type: CertType) -> String {
        let http = self.http();
        // ALLOC: one node's certificates, a few KiB, on an administrator request.
        let mut out = String::from("{");
        for (i, id) in cert_type.ids().iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            write_str(&mut out, id);
            out.push_str(":[");
            if *id == "http" {
                for (n, cert) in http.iter().flat_map(|h| h.iter()).enumerate() {
                    if n > 0 {
                        out.push(',');
                    }
                    certificate(&mut out, cert);
                }
            }
            out.push(']');
        }
        out.push('}');
        out
    }

    /// `GET api/ssl/certs`: this node's key material, or stock's `keystore is not initialized`
    /// (with status 200, as stock answers it) without edge TLS.
    #[must_use]
    pub fn ssl_certs(&self) -> String {
        let Some(http) = self.http() else {
            // ALLOC: a fixed body.
            return r#"{"status":"BAD_REQUEST","message":"keystore is not initialized"}"#
                .to_owned();
        };
        // ALLOC: one node's certificates, a few KiB, on an administrator request.
        let mut out = String::from(r#"{"http_certificates_list":["#);
        for (n, cert) in http.iter().filter(|c| c.has_private_key).enumerate() {
            if n > 0 {
                out.push(',');
            }
            out.push_str(r#"{"issuer_dn":"#);
            opt_str(&mut out, cert.issuer_dn.as_deref());
            out.push_str(r#","subject_dn":"#);
            opt_str(&mut out, cert.subject_dn.as_deref());
            out.push_str(r#","san":"#);
            write_str(&mut out, &cert.san);
            out.push_str(r#","not_before":"#);
            write_str(&mut out, &cert.not_before);
            out.push_str(r#","not_after":"#);
            write_str(&mut out, &cert.not_after);
            out.push('}');
        }
        out.push_str(r#"],"transport_certificates_list":null}"#);
        out
    }
}

/// One certificate as `CertificateInfo.toXContent` writes it, in its field order, except that
/// `not_before` carries the real start rather than stock's copy of `not_after`.
fn certificate(out: &mut String, cert: &CertEntry) {
    out.push_str(r#"{"format":"pem","alias":null,"subject_dn":"#);
    opt_str(out, cert.subject_dn.as_deref());
    out.push_str(r#","san":"#);
    write_str(out, &cert.san);
    out.push_str(r#","serial_number":"#);
    write_str(out, &cert.serial_number);
    out.push_str(r#","issuer_dn":"#);
    opt_str(out, cert.issuer_dn.as_deref());
    out.push_str(if cert.has_private_key {
        r#","has_private_key":true,"not_after":"#
    } else {
        r#","has_private_key":false,"not_after":"#
    });
    write_str(out, &cert.not_after);
    out.push_str(r#","not_before":"#);
    write_str(out, &cert.not_before);
    out.push('}');
}

/// Answers another node's call for this node's certificates.
pub struct CertsHandler(pub Arc<Certificates>);

impl Handler for CertsHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let cert_type = CertType::read(&mut Input::new(request.message)).map_err(|e| {
            // ALLOC: error path, one bounded wire-parse error.
            RemoteException::status(&format!("bad certificates request: {e}"), "BAD_REQUEST")
        })?;
        write_answer(&self.0.local_body(cert_type), out).map_err(|_| {
            RemoteException::status("the answer is too large to send", "INTERNAL_SERVER_ERROR")
        })
    }
}

/// Reads a peer's answer, for the forwarder.
/// A body that is not one JSON object is refused, so it cannot break the listing it joins.
pub(crate) fn read_peer(message: &[u8]) -> Option<String> {
    read_answer(&mut Input::new(message)).ok().filter(|b| {
        matches!(
            oss_doc::mapping::json::parse(b.as_bytes()),
            Ok(oss_doc::mapping::json::Json::Obj(_))
        )
    })
}

#[cfg(test)]
#[path = "security_certs/tests.rs"]
mod tests;
