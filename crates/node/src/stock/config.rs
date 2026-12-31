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
    /// path may rejoin as a new node; kept with its state by a
    /// cluster-manager-eligible one.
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
    /// Where it keeps its term and state, when cluster-manager-eligible.
    pub(crate) manager: Option<super::manager::Eligible>,
    /// Where the stock shards this member holds live, when it holds them
    /// (`serverless.node.stock_shards`): `stock/` under its local copy
    /// directory.
    pub(crate) stock_dir: Option<std::path::PathBuf>,
    /// The query pool a search of the stock shards held here keeps its hits
    /// in: a member's query share of `serverless.node.memory_bytes`.
    pub(crate) stock_query_bytes: usize,
    /// How the stock copies held here merge their small segments: the
    /// node's `serverless.writer.merge.*` settings.
    pub(crate) stock_merge: crate::writer::MergeConfig,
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
        let cluster = get("OSS_CLUSTER").unwrap_or_else(|| DEFAULT_CLUSTER.to_owned());
        let manager = super::manager::Eligible::read(settings)?;
        let fresh = random_id()?;
        let id = match &manager {
            Some(eligible) => eligible.open(&cluster, || fresh)?.node_id().to_owned(),
            None => fresh,
        };
        let ephemeral = random_id()?;
        let tls = super::tls::read(settings, &cluster)?;
        let placement = super::placement::Placement::read(settings)?;
        let data = if placement.serves() {
            // The lease and the write log are keyed by the node's name, so a
            // restarted member takes up the epochs its last process left.
            let name = get("OSS_NODE_ID").ok_or(
                "a member serving a storage mode names itself ([node.name]): its lease and write log are kept under that name",
            )?;
            Some(Arc::new(data(settings, &name, &placement)?))
        } else {
            None
        };
        let stock_dir = if placement.holds_stock() {
            let dir = get("OSS_LOCAL_COPY_DIR").filter(|d| !d.trim().is_empty()).ok_or(
                "a member holding stock shards ([serverless.node.stock_shards]) keeps them under [serverless.node.local_copy_dir]: name one",
            )?;
            Some(super::placement::stock_root(&dir))
        } else {
            None
        };
        // A member holding stock shards searches them in its query share.
        let stock_query_bytes = if placement.holds_stock() {
            let memory_bytes =
                crate::boot::config::memory_bytes(get("OSS_MEMORY_BYTES").as_deref())?;
            (memory_bytes / 100).saturating_mul(crate::boot::config::QUERY_PERCENT)
        } else {
            0
        };
        let mut stock_merge = crate::writer::MergeConfig::read(&|key| get(key))?;
        // Until a writer role's gate is shared, a member holding stock copies
        // merges in a pool of its own of twice the cap: the cap is held to an
        // eighth of its memory, so that pool is at most a quarter.
        if placement.holds_stock() {
            let memory_bytes =
                crate::boot::config::memory_bytes(get("OSS_MEMORY_BYTES").as_deref())?;
            let eighth = u64::try_from(memory_bytes / 8).unwrap_or(u64::MAX);
            stock_merge.max_merged_segment_bytes = stock_merge
                .max_merged_segment_bytes
                .min(eighth.max(1 << 20));
        }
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
            manager,
            stock_dir,
            stock_query_bytes,
            stock_merge,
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
        if self.manager.is_some() {
            super::manager::announce(&mut node);
        }
        node
    }
}

/// The serverless node configuration of a member serving a storage mode,
/// under `id`, the member's name: the lease and the write log are keyed by
/// it. What a stock member does not run is refused by name.
///
/// A member serving `ebs` names a local copy directory and runs what an
/// `ebs` shard needs: the quorum write log's replica and writer, and copy
/// confirmations (spec `docs/specs/stock-ebs`). No serverless cluster
/// setting reaches a member, so these switches, read at start on a
/// serverless node, are on there; the rest take their defaults. Its zone is
/// the `zone` it announces (`serverless.node.attributes`).
fn data(
    settings: &NodeSettings,
    id: &str,
    placement: &super::placement::Placement,
) -> Result<NodeConfig, String> {
    // The zone Java's awareness sees is the one announced; stock's
    // `node.attr.zone`, which a member does not announce, may only agree.
    let stock = settings
        .get(ZONE_VARIABLE)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty());
    let zone = match (placement.attribute(ZONE), stock) {
        (Some(announced), Some(stock)) if announced != stock => {
            return Err(format!(
                "[node.attr.{ZONE}] is [{stock}] but [serverless.node.attributes] announces \
                 [{announced}]: a member's zone is the one it announces, so name it there alone"
            ));
        }
        (Some(announced), _) => Some(announced.to_owned()),
        (None, stock) => stock,
    };
    let copies = settings
        .get("OSS_LOCAL_COPY_DIR")
        .is_some_and(|dir| !dir.is_empty());
    let ebs = placement.serves_mode("ebs");
    if ebs && !copies {
        return Err(
            "a member serving ebs ([serverless.node.stock_storage]) keeps its copies and its \
             quorum log replica in [serverless.node.local_copy_dir]: name one"
                .to_owned(),
        );
    }
    let config = NodeConfig::from_lookup(|key| match key {
        // ALLOC: the id, once a start.
        "OSS_NODE_ID" => Some(id.to_owned()),
        // ALLOC: the zone, once a start.
        ZONE_VARIABLE => zone.clone(),
        _ if ebs && EBS_SWITCHES.contains(&key) => Some("true".to_owned()),
        _ => settings.get(key),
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
    if config.buckets_enabled {
        return refused("shared buckets");
    }
    if copies && !ebs {
        return refused(
            "local copies ([serverless.node.local_copy_dir]) unless it serves ebs \
             ([serverless.node.stock_storage])",
        );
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

/// The attribute naming a member's zone, as a serverless node's.
const ZONE: &str = oss_cluster::zones::DEFAULT_ATTRIBUTE;

/// Where the node's settings put stock's `node.attr.zone`.
const ZONE_VARIABLE: &str = "OSS_NODE_ATTR_ZONE";

/// The switches read at start that a member serving `ebs` runs, forced on:
/// copy confirmations (`serverless.copies.holder.enabled`, which the
/// lookup asks under its variable) and the quorum write log's replica and
/// writer. A node's settings cannot name them: they are cluster settings.
const EBS_SWITCHES: [&str; 3] = [
    "OSS_EBS_COPY_CONFIRM",
    "serverless.wal.node_log.quorum.replica.enabled",
    "serverless.wal.node_log.quorum.enabled",
];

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
