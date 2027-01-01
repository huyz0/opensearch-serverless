//! The parts of a cluster state that a `cluster:monitor/state` request asks
//! for, as the elected cluster manager answers it.
//!
//! Ported from `TransportClusterStateAction.buildResponse` in
//! `server/src/main/java/org/opensearch/action/admin/cluster/state/TransportClusterStateAction.java`
//! at 3.10.0. The answer always carries the state's name, version and
//! uuid, and a metadata holding the cluster uuid and the coordination
//! metadata; every other part is empty, as a new Java builder leaves it,
//! unless asked for. Named indices keep only their own routing and
//! metadata. Java drops the metadata customs its API context leaves out
//! and the private state customs. Every core custom is in that context
//! and public (their `context()` and `isPrivate()` at 3.10.0), so all are
//! kept; the bundled plugins' customs this crate decodes are assumed to
//! be too, which no recording checks yet.

use crate::blocks::ClusterBlocks;
use crate::customs::graveyard::Graveyard;
use crate::customs::value::Value;
use crate::map::Map;
use crate::metadata::Metadata;
use crate::metadata::parts::StringMap;
use crate::nodes::DiscoveryNodes;
use crate::routing::RoutingTable;
use crate::state::ClusterState;
use crate::wire::generic::GenericValue;
use crate::wire::settings::Settings;

/// `ClusterState.Builder`'s `minimumClusterManagerNodesOnPublishingClusterManager`
/// before it is set.
const UNSET_MINIMUM: i32 = -1;
/// `GenericValue`'s tag of a hash map, as `DiffableStringMap` writes an
/// empty one.
const HASH_MAP: u8 = 10;

/// Which parts of the state are asked for (`ClusterStateRequest`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Parts {
    /// The nodes.
    pub nodes: bool,
    /// The routing table.
    pub routing_table: bool,
    /// The metadata.
    pub metadata: bool,
    /// The blocks.
    pub blocks: bool,
    /// The state's customs.
    pub customs: bool,
}

impl Parts {
    /// Whether the answer depends on which indices are named: only the
    /// routing table and the metadata are filtered by them, and Java
    /// resolves the names only for these.
    pub fn resolves_indices(self) -> bool {
        self.routing_table || self.metadata
    }
}

/// The answer to a request for `parts` of `state`; `indices` are the
/// concrete index names the request resolves to, or none when it names no
/// index (the whole routing table and metadata).
pub fn view(state: &ClusterState, parts: Parts, indices: Option<&[String]>) -> ClusterState {
    ClusterState {
        // ALLOC: the name and uuid of one state per request.
        cluster_name: state.cluster_name.clone(),
        version: state.version,
        state_uuid: state.state_uuid.clone(),
        metadata: metadata(&state.metadata, parts.metadata, indices),
        routing_table: if parts.routing_table {
            routing(&state.routing_table, indices)
        } else {
            RoutingTable::default()
        },
        nodes: if parts.nodes {
            // ALLOC: a copy of the nodes, which the state bounds.
            state.nodes.clone()
        } else {
            DiscoveryNodes::default()
        },
        blocks: if parts.blocks {
            // ALLOC: a copy of the blocks, which the state bounds.
            state.blocks.clone()
        } else {
            ClusterBlocks::default()
        },
        customs: if parts.customs {
            // ALLOC: a copy of the customs, which the state bounds.
            state.customs.clone()
        } else {
            Map::new()
        },
        minimum_cluster_manager_nodes: UNSET_MINIMUM,
    }
}

/// The routing table: whole, or only the named indices' own at version 0.
fn routing(table: &RoutingTable, indices: Option<&[String]>) -> RoutingTable {
    let Some(names) = indices else {
        // ALLOC: one shared reference per index, which the state bounds.
        return table.clone();
    };
    let mut kept = RoutingTable::default();
    for name in names {
        if let Some(index) = table.indices.get(name) {
            // ALLOC: one shared reference per named index.
            kept.indices.insert(name.clone(), index.clone());
        }
    }
    kept
}

/// The metadata: whole, only the named indices' own with the version, or
/// no more than the uuid and the coordination metadata.
fn metadata(metadata: &Metadata, asked: bool, indices: Option<&[String]>) -> Metadata {
    if asked && indices.is_none() {
        // ALLOC: one shared reference per index and a copy of the rest.
        return metadata.clone();
    }
    let mut kept = Metadata {
        version: 0,
        // ALLOC: the uuid of one state per request.
        cluster_uuid: metadata.cluster_uuid.clone(),
        cluster_uuid_committed: false,
        // ALLOC: a copy of the voting configurations, which the state bounds.
        coordination: metadata.coordination.clone(),
        transient_settings: Settings::default(),
        persistent_settings: Settings::default(),
        hashes_of_consistent_settings: StringMap(GenericValue::Map {
            tag: HASH_MAP,
            entries: Vec::new(),
        }),
        indices: Map::new(),
        templates: Map::new(),
        customs: Map::new(),
    };
    // A new `Metadata.Builder` holds an empty graveyard.
    // ALLOC: one empty custom per request.
    kept.customs
        .insert(Graveyard::NAME.to_owned(), Box::new(Graveyard::default()));
    if let (true, Some(names)) = (asked, indices) {
        kept.version = metadata.version;
        for name in names {
            if let Some(index) = metadata.indices.get(name) {
                // ALLOC: one shared reference per named index.
                kept.indices.insert(name.clone(), index.clone());
            }
        }
    }
    kept
}
