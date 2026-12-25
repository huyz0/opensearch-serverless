//! A stock member's configuration, read from the node's settings:
//! `cluster.name`, `node.name`, `discovery.seed_hosts` as a stock node
//! reads them, and the transport address the serverless node binds
//! (`serverless.node.transport_addr`). Discovery and fault detection keep
//! the Java's defaults. A member that serves a storage mode also reads the
//! serverless node configuration its writers commit with: the object store
//! (`serverless.node.store` and its keys) and the lease timing, under the
//! member's `node.name`.

use std::net::SocketAddr;

use oss_stock_coordination::CoordinationSettings;
use oss_transport::node::{DiscoveryNode, TransportAddress};
use oss_transport::version::WireVersion;

use std::sync::Arc;

use crate::boot::NodeConfig;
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
    /// The serverless node configuration its writers commit with, when the
    /// member serves a storage mode.
    pub(crate) data: Option<Arc<NodeConfig>>,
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
        let placement = super::placement::Placement::read(settings)?;
        let data = if placement.serves() {
            // The lease and the write log are keyed by the node's name, so a
            // restarted member takes up the epochs its last process left.
            let name = get("OSS_NODE_ID").ok_or(
                "a member serving a storage mode names itself ([node.name]): its lease and write log are kept under that name",
            )?;
            Some(Arc::new(data(settings, &name)?))
        } else {
            None
        };
        Ok(Self {
            cluster,
            name: get("OSS_NODE_ID").unwrap_or_else(|| id.clone()),
            id,
            ephemeral,
            bind,
            seeds,
            coordination: CoordinationSettings::default(),
            tls,
            placement,
            data,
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

/// The serverless node configuration of a member serving a storage mode,
/// under `id`, the member's name: the lease and the write log are keyed by
/// it. What a stock member does not run is refused by name.
fn data(settings: &NodeSettings, id: &str) -> Result<NodeConfig, String> {
    let config = NodeConfig::from_lookup(|key| {
        if key == "OSS_NODE_ID" {
            // ALLOC: the id, once a start.
            Some(id.to_owned())
        } else {
            settings.get(key)
        }
    })
    .map_err(|e| format!("a member serving a storage mode writes to an object store: {e}"))?;
    let refused = |what: &str| {
        Err(format!(
            "a stock member serving a storage mode does not run {what}"
        ))
    };
    if config.branch.is_some() || config.branch_catalog.is_some() {
        return refused("on a branch");
    }
    let role = &config.state_role;
    if role.group.is_some() || role.metadata || role.members || role.shards {
        return refused("the state group");
    }
    if config.quorum_log.is_some() {
        return refused("the quorum log (ebs indices open in a later step)");
    }
    if config.buckets_enabled {
        return refused("shared buckets");
    }
    if config.local_copy.is_some() || config.peer_reads.is_some() {
        return refused("local copies ([serverless.node.local_copy_dir])");
    }
    if config.publish_after_copies.is_some() {
        return refused("the copy gate");
    }
    if config.advertise.is_some() {
        return refused(
            "a separate advertised address ([serverless.node.advertise_addr]): its lease names the transport address",
        );
    }
    Ok(config)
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
