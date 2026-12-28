use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicU64, Ordering};

use oss_stock_cluster_state::blocks::ClusterBlocks;
use oss_stock_cluster_state::metadata::coordination::CoordinationMetadata;
use oss_stock_cluster_state::metadata::parts::StringMap;
use oss_stock_cluster_state::{
    ClusterState, DiscoveryNodes, GenericValue, Map, Metadata, RoutingTable, Set, SettingValue,
    Settings,
};
use oss_transport::node::{DiscoveryNode, NodeRole, TransportAddress};
use oss_transport::version::WireVersion;

/// A node named `id`, cluster-manager-eligible when `manager`.
pub(crate) fn node(id: &str, manager: bool) -> DiscoveryNode {
    node_with_ephemeral(id, &format!("{id}-eph"), manager)
}

/// As [`node`], with its ephemeral id given (a restarted node).
pub(crate) fn node_with_ephemeral(id: &str, ephemeral: &str, manager: bool) -> DiscoveryNode {
    DiscoveryNode {
        name: String::new(),
        id: id.into(),
        ephemeral_id: ephemeral.into(),
        host_name: "10.0.0.1".into(),
        host_address: "10.0.0.1".into(),
        address: TransportAddress {
            ip: IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            host: "10.0.0.1".into(),
            port: 9300,
        },
        stream_address: None,
        attributes: Vec::new(),
        roles: if manager {
            vec![
                NodeRole::new("cluster_manager", "m", false),
                NodeRole::data(),
            ]
        } else {
            vec![NodeRole::data()]
        },
        version: WireVersion::SHELL,
    }
}

/// A voting configuration of node ids.
pub(crate) fn config(ids: &[&str]) -> Set<String> {
    Set::from_vec(ids.iter().map(|id| (*id).to_owned()).collect())
}

/// Hands out state UUIDs, as the Java draws a fresh random one per state.
static NEXT_UUID: AtomicU64 = AtomicU64::new(1);

/// `CoordinationStateTestCluster.clusterState`: `value` stands for the
/// state's content, kept as the persistent setting `value`; the state UUID
/// is fresh.
pub(crate) fn state(
    term: i64,
    version: i64,
    local: &DiscoveryNode,
    committed: &Set<String>,
    accepted: &Set<String>,
    value: i64,
) -> ClusterState {
    let mut nodes = Map::new();
    nodes.insert(local.id.clone(), local.clone());
    ClusterState {
        cluster_name: "opensearch".into(),
        version,
        state_uuid: format!("uuid-{}", NEXT_UUID.fetch_add(1, Ordering::Relaxed)),
        metadata: Metadata {
            version: 0,
            cluster_uuid: "cluster-uuid".into(),
            cluster_uuid_committed: false,
            coordination: CoordinationMetadata {
                term,
                last_committed: committed.clone(),
                last_accepted: accepted.clone(),
                exclusions: Set::default(),
            },
            transient_settings: Settings::default(),
            persistent_settings: Settings(
                [("value".to_owned(), SettingValue::String(value.to_string()))]
                    .into_iter()
                    .collect(),
            ),
            hashes_of_consistent_settings: StringMap(GenericValue::Map {
                tag: 9,
                entries: Vec::new(),
            }),
            indices: Map::new(),
            templates: Map::new(),
            customs: Map::new(),
        },
        routing_table: RoutingTable::default(),
        nodes: DiscoveryNodes {
            cluster_manager: None,
            nodes,
        },
        blocks: ClusterBlocks::default(),
        customs: Map::new(),
        minimum_cluster_manager_nodes: -1,
    }
}

/// The value [`state`] was given.
pub(crate) fn value(state: &ClusterState) -> i64 {
    state
        .metadata
        .persistent_settings
        .get("value")
        .and_then(|v| v.parse().ok())
        .expect("a test state")
}

/// A seeded xorshift generator, so a failing run replays.
pub(crate) struct Rng(u64);

impl Rng {
    pub(crate) fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    pub(crate) fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    /// In `low..=high`.
    pub(crate) fn between(&mut self, low: i64, high: i64) -> i64 {
        let span = u64::try_from(high - low + 1).expect("a range");
        low + i64::try_from(self.next() % span).expect("in range")
    }

    /// `rarely()`: about one time in ten.
    pub(crate) fn rarely(&mut self) -> bool {
        self.next().is_multiple_of(10)
    }

    pub(crate) fn coin(&mut self) -> bool {
        self.next().is_multiple_of(2)
    }

    pub(crate) fn index(&mut self, len: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(len).expect("len")).expect("index")
    }
}
