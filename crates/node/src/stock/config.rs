//! A stock member's configuration, read from the node's settings:
//! `cluster.name`, `node.name`, `discovery.seed_hosts` as a stock node
//! reads them, and the transport address the serverless node binds
//! (`serverless.node.transport_addr`). Discovery and fault detection keep
//! the Java's defaults.

use std::net::SocketAddr;

use oss_stock_coordination::CoordinationSettings;
use oss_transport::node::{DiscoveryNode, TransportAddress};
use oss_transport::version::WireVersion;

use crate::boot::persisted::node_settings::NodeSettings;

/// Stock's default `cluster.name`.
const DEFAULT_CLUSTER: &str = "opensearch";
/// Stock's default transport address.
const DEFAULT_BIND: &str = "127.0.0.1:9300";

/// What a member starts with.
#[derive(Debug, Clone)]
pub(crate) struct MemberConfig {
    /// `cluster.name`.
    pub(crate) cluster: String,
    /// `node.name`.
    pub(crate) name: String,
    /// The node id: new each start, as a non-voting member with no data
    /// path may rejoin as a new node.
    pub(crate) id: String,
    /// The process's ephemeral id.
    pub(crate) ephemeral: String,
    /// Where the transport listens.
    pub(crate) bind: SocketAddr,
    /// `discovery.seed_hosts`.
    pub(crate) seeds: Vec<String>,
    /// The discovery and fault-detection settings, the Java's defaults.
    pub(crate) coordination: CoordinationSettings,
    /// The transport's TLS, when the security plugin's settings turn it on.
    pub(crate) tls: Option<oss_transport::secure::Security>,
    /// The storage modes served and the attributes announced.
    pub(crate) placement: super::placement::Placement,
}

impl MemberConfig {
    /// Reads the configuration from the node's settings.
    ///
    /// # Errors
    ///
    /// A transport address that does not parse, no seed host, no
    /// randomness for the node's ids, or transport TLS settings refused.
    pub(crate) fn read(settings: &NodeSettings) -> Result<Self, String> {
        let get = |name: &str| settings.get(name).filter(|v| !v.trim().is_empty());
        let bind: SocketAddr = get("OSS_TRANSPORT_ADDR")
            .unwrap_or_else(|| DEFAULT_BIND.to_owned())
            .parse()
            .map_err(|e| format!("transport address: {e}"))?;
        // The node advertises the address it binds: a wildcard or a port
        // chosen at bind would send the manager nowhere.
        if bind.ip().is_unspecified() || bind.port() == 0 {
            return Err(format!(
                "transport address {bind}: a stock member advertises the address it binds, so it names a host and a port"
            ));
        }
        let seeds = crate::boot::config::membership::seeds::parse(
            &get("OSS_DISCOVERY_SEED_HOSTS").unwrap_or_default(),
        )?;
        if seeds.is_empty() {
            return Err(
                "[discovery.seed_hosts] names no host: a stock member finds its cluster through it"
                    .to_owned(),
            );
        }
        let id = random_id()?;
        let ephemeral = random_id()?;
        let cluster = get("OSS_CLUSTER").unwrap_or_else(|| DEFAULT_CLUSTER.to_owned());
        let tls = super::tls::read(settings, &cluster)?;
        Ok(Self {
            cluster,
            name: get("OSS_NODE_ID").unwrap_or_else(|| id.clone()),
            id,
            ephemeral,
            bind,
            seeds,
            coordination: CoordinationSettings::default(),
            tls,
            placement: super::placement::Placement::read(settings)?,
        })
    }

    /// This node as its handshake and its joins describe it, listening on
    /// `bound`: no role unless it serves a storage mode
    /// (`super::placement`).
    pub(crate) fn local(&self, bound: SocketAddr) -> DiscoveryNode {
        let ip = bound.ip();
        let mut node = DiscoveryNode {
            name: self.name.clone(),
            id: self.id.clone(),
            ephemeral_id: self.ephemeral.clone(),
            host_name: ip.to_string(),
            host_address: ip.to_string(),
            address: TransportAddress {
                ip,
                host: ip.to_string(),
                port: i32::from(bound.port()),
            },
            stream_address: None,
            attributes: Vec::new(),
            roles: Vec::new(),
            version: WireVersion::SHELL,
        };
        self.placement.announce(&mut node);
        node
    }
}

/// A random id, 22 characters as the Java's `UUIDs.randomBase64UUID`
/// (here URL-safe hex of 11 bytes).
fn random_id() -> Result<String, String> {
    use ring::rand::SecureRandom;
    let mut bytes = [0u8; 11];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "no randomness for the node's ids".to_owned())?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
#[path = "config_tests.rs"]
mod tests;
