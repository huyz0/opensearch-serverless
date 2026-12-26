//! Transport TLS as the security plugin runs it (docs/specs/stock-transport-tls), for a stock
//! member joining a cluster that runs the plugin: every channel is TLS with a certificate both
//! ways, an accepted peer's requests are let through only when its certificate names a node of
//! the cluster, and every request this member sends names its cluster in the header the
//! plugin's own nodes send.

use std::io;
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Instant;

use oss_transport::secure::{ChannelSecurity, Secured, Security};
use rustls::pki_types::ServerName;
use rustls::{ClientConnection, Connection, ServerConnection};

mod config;
#[cfg(test)]
#[path = "http_tests.rs"]
mod http_tests;
pub mod nodes;
mod session;
#[cfg(test)]
mod test_certs;

pub use config::Pems;

/// The client side of a member's HTTPS to a Java node: the node's certificate must chain to
/// `trusted_cas` (PEM) and, when `verify_hostname`, name the address dialed; the member
/// presents no certificate of its own.
///
/// # Errors
///
/// CAs that do not read, named.
pub fn http_client(
    trusted_cas: &[u8],
    verify_hostname: bool,
) -> Result<Arc<rustls::ClientConfig>, String> {
    config::http_client(trusted_cas, verify_hostname)
}
pub use nodes::NodeNames;

/// The header naming the sender's cluster on every request between nodes.
pub const REMOTE_CLUSTER_HEADER: &str = "_opendistro_security_remotecn";

/// The header saying a request between nodes began on the sending node
/// itself, with no user: the plugin lets such a request through from a node
/// it trusts. A Java node adds it, set to `LOCAL`, to every request that has
/// no origin yet; every request a member sends is its own.
pub const ORIGIN_HEADER: &str = "_opendistro_security_origin_header";

/// The node OID the plugin looks for when `plugins.security.cert.oid` is not set.
pub const DEFAULT_NODE_OID: &str = "1.2.3.4.5.5";

/// What a member read from its settings.
#[derive(Debug, Clone)]
pub struct TlsSettings {
    /// Its certificate, key and trusted CAs.
    pub pems: Pems,
    /// `plugins.security.nodes_dn`.
    pub nodes_dn: Vec<String>,
    /// `plugins.security.cert.oid`.
    pub node_oid: String,
    /// Whether a server's certificate must name the address connected to.
    pub verify_hostname: bool,
    /// The cluster's name.
    pub cluster: String,
}

/// The member's transport TLS.
pub struct StockTls {
    configs: config::Configs,
    nodes: NodeNames,
    node_oid: String,
    headers: Vec<(String, String)>,
}

impl std::fmt::Debug for StockTls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StockTls")
            .field("nodes", &self.nodes)
            .finish_non_exhaustive()
    }
}

impl StockTls {
    /// Builds it.
    ///
    /// # Errors
    ///
    /// A certificate, key or CA that does not read, or a node name pattern that does not
    /// compile, named.
    pub fn new(settings: &TlsSettings) -> Result<Self, String> {
        Ok(Self {
            configs: config::build(&settings.pems, settings.verify_hostname)?,
            nodes: NodeNames::new(&settings.nodes_dn)?,
            // ALLOC: once at start.
            node_oid: settings.node_oid.clone(),
            // ALLOC: two headers, once at start.
            headers: vec![
                (REMOTE_CLUSTER_HEADER.to_owned(), settings.cluster.clone()),
                (ORIGIN_HEADER.to_owned(), "LOCAL".to_owned()),
            ],
        })
    }

    /// For the member's transport server and client.
    #[must_use]
    pub fn security(self) -> Security {
        Security(Arc::new(self))
    }

    /// The check of an accepted peer whose leaf certificate is `leaf`.
    fn check_of(&self, leaf: Option<&[u8]>) -> nodes::NodeCheck {
        let principal = leaf.and_then(oss_x500::principal::of_certificate);
        // A subject Java would fail on or print differently names no node, whatever its
        // alternative names carry: the plugin's request would fail before the OID check.
        let node = principal.as_deref().is_some_and(|p| {
            self.nodes.matches(p) || leaf.is_some_and(|der| nodes::carries_oid(der, &self.node_oid))
        });
        if !node {
            let shown = principal.as_deref().unwrap_or_default();
            oss_obs::warn!(
                "transport peer is not a node of the cluster",
                principal = shown
            );
        }
        nodes::NodeCheck { principal, node }
    }
}

fn tls_error(e: rustls::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e)
}

impl ChannelSecurity for StockTls {
    fn accept(&self, stream: &TcpStream, deadline: Instant) -> io::Result<Secured> {
        let mut tls = Connection::Server(
            ServerConnection::new(Arc::clone(&self.configs.server)).map_err(tls_error)?,
        );
        session::handshake(&mut tls, stream, deadline)?;
        let leaf = tls
            .peer_certificates()
            .and_then(|c| c.first())
            // ALLOC: the peer's certificate, once per accepted channel.
            .map(|c| c.as_ref().to_vec());
        let check = self.check_of(leaf.as_deref());
        let (read, write) = session::halves(tls, stream)?;
        Ok(Secured {
            read: Box::new(read),
            write: Box::new(write),
            authorize: Box::new(check),
        })
    }

    fn connect(
        &self,
        stream: &TcpStream,
        peer: SocketAddr,
        deadline: Instant,
    ) -> io::Result<Secured> {
        let name = ServerName::IpAddress(peer.ip().into());
        let mut tls = Connection::Client(
            ClientConnection::new(Arc::clone(&self.configs.client), name).map_err(tls_error)?,
        );
        session::handshake(&mut tls, stream, deadline)?;
        let (read, write) = session::halves(tls, stream)?;
        Ok(Secured {
            read: Box::new(read),
            write: Box::new(write),
            // Answers on a channel this member opened come from the peer it chose.
            authorize: Box::new(nodes::NodeCheck {
                principal: None,
                node: true,
            }),
        })
    }

    fn request_headers(&self) -> &[(String, String)] {
        &self.headers
    }
}
