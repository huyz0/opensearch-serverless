use oss_stock_cluster_state::blocks::ClusterBlocks;
use oss_stock_cluster_state::metadata::coordination::CoordinationMetadata;
use oss_stock_cluster_state::metadata::parts::StringMap;
use oss_stock_cluster_state::{
    ClusterState, DiscoveryNodes, GenericValue, Map, Metadata, RoutingTable, Settings,
};

/// A state at `version`, with metadata and routing versions of their own.
pub(crate) fn state(version: i64) -> ClusterState {
    ClusterState {
        cluster_name: "rig".to_owned(),
        version,
        state_uuid: format!("uuid-{version}"),
        metadata: Metadata {
            version: 100,
            cluster_uuid: "cluster".to_owned(),
            cluster_uuid_committed: true,
            coordination: CoordinationMetadata::default(),
            transient_settings: Settings::default(),
            persistent_settings: Settings::default(),
            hashes_of_consistent_settings: StringMap(GenericValue::Map {
                tag: 10,
                entries: Vec::new(),
            }),
            indices: Map::new(),
            templates: Map::new(),
            customs: Map::new(),
        },
        routing_table: RoutingTable {
            version: 200,
            indices: Map::new(),
        },
        nodes: DiscoveryNodes::default(),
        blocks: ClusterBlocks::default(),
        customs: Map::new(),
        minimum_cluster_manager_nodes: -1,
    }
}
