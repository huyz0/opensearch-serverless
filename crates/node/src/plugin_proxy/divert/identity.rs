//! What a route node's connections to the stock cluster carry: the trust
//! every connection uses for an `https` origin, and the route node's own
//! identity, a client certificate or basic auth, sent only with the
//! questions the route node asks for itself (a create's check, the look at
//! Java's plugins, the health check, a release), never with a forwarded
//! request or a question asked with a client's credentials.
//!
//! The files are node-local (`serverless.node.stock_*`), read once when the
//! node assembles: replacing one takes a restart.

use std::sync::Arc;
use std::time::Duration;

use ureq::RequestBuilder;
use ureq::tls::{Certificate, ClientCert, PemItem, PrivateKey, RootCerts, TlsConfig};
use ureq::typestate::WithoutBody;

use crate::assemble::StockIdentityFiles;
use crate::plugin_proxy::relay;

/// The most a node-local file of the identity may hold.
const FILE_BYTES: u64 = 1 << 20;

/// The trust and the route node's own identity toward the stock cluster.
pub(crate) struct Identity {
    /// The certificates trusted for an `https` origin; `None`, the agent's
    /// own roots.
    roots: Option<RootCerts>,
    /// The client certificate presented on the route node's own questions.
    client: Option<ClientCert>,
    /// The `authorization` value sent with the route node's own questions.
    basic: Option<Arc<str>>,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field("roots", &self.roots.is_some())
            .field("client", &self.client.is_some())
            .field("basic", &self.basic.is_some())
            .finish()
    }
}

impl Identity {
    /// No trust of its own and no identity: what a node with none of the
    /// files set uses.
    pub(crate) fn none() -> Self {
        Self {
            roots: None,
            client: None,
            basic: None,
        }
    }

    /// The identity `files` name, each read whole.
    ///
    /// # Errors
    ///
    /// A file unreadable, larger than 1 MiB, or not what its setting
    /// holds: PEM certificates, one PEM private key, `user:password`.
    pub(crate) fn load(files: &StockIdentityFiles) -> Result<Self, String> {
        let roots = match &files.ca {
            Some(path) => {
                let certs = certificates(&read(path)?, path)?;
                Some(RootCerts::new_with_certs(&certs))
            }
            None => None,
        };
        let client = match &files.cert_and_key {
            Some((cert, key)) => {
                let chain = certificates(&read(cert)?, cert)?;
                let key = private_key(&read(key)?, key)?;
                Some(ClientCert::new_with_certs(&chain, key))
            }
            None => None,
        };
        let basic = match &files.basic {
            Some(path) => Some(Arc::from(basic(&read(path)?, path)?)),
            None => None,
        };
        Ok(Self {
            roots,
            client,
            basic,
        })
    }

    /// Whether the route node's own questions to `origin` carry an identity:
    /// a client certificate over `https`, or basic auth where
    /// [`Own::authorization`] sends it.
    pub(crate) fn speaks_to(&self, origin: &str) -> bool {
        (self.client.is_some() && origin.starts_with("https://"))
            || (self.basic.is_some() && private_line(origin))
    }

    /// The agent for forwarded requests and questions asked with a client's
    /// credentials: the trust, and no identity of the route node's.
    pub(crate) fn agent(&self, connect: Duration, timeout: Duration) -> ureq::Agent {
        relay::agent_with(connect, timeout, self.tls(None))
    }

    /// The agent and `authorization` for the route node's own questions.
    pub(crate) fn own(&self, connect: Duration, timeout: Duration) -> Own {
        Own {
            agent: relay::agent_with(connect, timeout, self.tls(self.client.clone())),
            authorization: self.basic.clone(),
            warned: Arc::default(),
        }
    }

    fn tls(&self, client: Option<ClientCert>) -> TlsConfig {
        let mut tls = TlsConfig::builder().client_cert(client);
        if let Some(roots) = &self.roots {
            tls = tls.root_certs(roots.clone());
        }
        tls.build()
    }
}

/// Loads the identity `files` name into `upstream`, before any agent is
/// made from it, and whether the node checks every request (`guarded`). A
/// second assembly of the node keeps the first's identity.
///
/// # Errors
///
/// A file [`Identity::load`] refuses, which stops the node's start.
pub(crate) fn install(
    upstream: &super::Upstream,
    files: &StockIdentityFiles,
    guarded: bool,
) -> Result<(), crate::assemble::AssembleError> {
    upstream
        .guarded
        .store(guarded, std::sync::atomic::Ordering::Relaxed);
    let identity = Identity::load(files).map_err(crate::assemble::AssembleError::Settings)?;
    if upstream.identity.set(Arc::new(identity)).is_err() {
        oss_obs::info!("the stock identity was already loaded; changed files take a restart");
    }
    Ok(())
}

/// The route node's own questions to the stock cluster: every request made
/// here presents its client certificate, and carries its basic auth when
/// the origin is `https` or on this host's loopback, never in the clear
/// over a network.
#[derive(Clone)]
pub(crate) struct Own {
    agent: ureq::Agent,
    authorization: Option<Arc<str>>,
    /// Whether withholding the basic auth from a plain origin was logged.
    warned: Arc<std::sync::atomic::AtomicBool>,
}

impl Own {
    /// The agent, presenting the route node's client certificate, if any.
    pub(crate) fn agent(&self) -> &ureq::Agent {
        &self.agent
    }

    /// The `authorization` value sent as the route node to `url`, if any:
    /// none unless `url` is `https` or on this host's loopback.
    pub(crate) fn authorization(&self, url: &str) -> Option<&str> {
        let value = self.authorization.as_deref()?;
        if private_line(url) {
            return Some(value);
        }
        if !self.warned.swap(true, std::sync::atomic::Ordering::Relaxed) {
            oss_obs::warn!(
                "the stock cluster's origin is plain http off this host, so the route node's basic auth is not sent",
                upstream = url
                    .split('/')
                    .take(3)
                    .collect::<Vec<_>>()
                    .join("/")
                    .as_str()
            );
        }
        None
    }

    /// `GET url` as the route node.
    pub(crate) fn get(&self, url: &str) -> RequestBuilder<WithoutBody> {
        let get = self.agent.get(url);
        match self.authorization(url) {
            Some(value) => get.header("authorization", value),
            None => get,
        }
    }
}

/// Whether `url` is `https`, or plain `http` to this host's loopback.
fn private_line(url: &str) -> bool {
    if url.starts_with("https://") {
        return true;
    }
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or_default();
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => authority
            .rsplit_once(':')
            .map_or(authority, |(host, _)| host),
    };
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

fn read(path: &std::path::Path) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    let file = std::fs::File::open(path)
        .map_err(|e| format!("[{}] cannot be read: {e}", path.display()))?;
    // ALLOC: one node-local file at assembly, at most FILE_BYTES.
    let mut bytes = Vec::new();
    let bounded = file.take(FILE_BYTES.saturating_add(1));
    // The read is bounded by the `take` above (1 MiB and a byte), once at
    // assembly.
    #[allow(clippy::disallowed_methods)]
    let read = { bounded }.read_to_end(&mut bytes);
    read.map_err(|e| format!("[{}] cannot be read: {e}", path.display()))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > FILE_BYTES {
        return Err(format!("[{}] is larger than 1 MiB", path.display()));
    }
    Ok(bytes)
}

fn certificates(pem: &[u8], path: &std::path::Path) -> Result<Vec<Certificate<'static>>, String> {
    let mut certs = Vec::new();
    for item in ureq::tls::parse_pem(pem) {
        match item {
            Ok(PemItem::Certificate(cert)) => certs.push(cert),
            Ok(_) => {}
            Err(e) => return Err(format!("[{}] is not PEM: {e}", path.display())),
        }
    }
    if certs.is_empty() {
        return Err(format!("[{}] holds no PEM certificate", path.display()));
    }
    Ok(certs)
}

fn private_key(pem: &[u8], path: &std::path::Path) -> Result<PrivateKey<'static>, String> {
    let mut keys = ureq::tls::parse_pem(pem).filter_map(|item| match item {
        Ok(PemItem::PrivateKey(key)) => Some(Ok(key)),
        Ok(_) => None,
        Err(e) => Some(Err(e)),
    });
    match (keys.next(), keys.next()) {
        (Some(Ok(key)), None) => Ok(key),
        (Some(Err(e)), _) | (Some(Ok(_)), Some(Err(e))) => {
            Err(format!("[{}] is not PEM: {e}", path.display()))
        }
        (None, _) => Err(format!("[{}] holds no PEM private key", path.display())),
        (Some(Ok(_)), Some(Ok(_))) => Err(format!(
            "[{}] holds more than one private key",
            path.display()
        )),
    }
}

/// `user:password` on the file's one line (a trailing line end left out)
/// as a basic `authorization` value.
fn basic(bytes: &[u8], path: &std::path::Path) -> Result<String, String> {
    use base64::Engine as _;
    let text =
        std::str::from_utf8(bytes).map_err(|_| format!("[{}] is not UTF-8", path.display()))?;
    let line = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    let good = line
        .split_once(':')
        .is_some_and(|(user, _)| !user.is_empty())
        && !line.contains(['\r', '\n']);
    if !good {
        return Err(format!(
            "[{}] must hold one line, user:password",
            path.display()
        ));
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(line);
    Ok(format!("Basic {encoded}"))
}

#[cfg(test)]
#[path = "identity_tests.rs"]
mod tests;
