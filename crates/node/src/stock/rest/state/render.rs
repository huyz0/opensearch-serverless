//! The XContent of the cluster-state parts a member renders: blocks, nodes,
//! the routing table and the routing nodes (`ClusterState.toXContent`).

use std::borrow::Cow;
use std::collections::HashMap;

use oss_stock_cluster_state::blocks::ClusterBlock;
use oss_stock_cluster_state::routing::IndexRoutingTable;
use oss_stock_cluster_state::routing::recovery::RecoverySource;
use oss_stock_cluster_state::routing::shard::{AllocationId, ShardRouting, state};
use oss_stock_cluster_state::{ClusterState, RoutingTable};
use oss_transport::node::DiscoveryNode;

use super::super::java_order::order;
use super::super::json;
use super::shard::shard;

/// A part this node does not render, named for the refusal.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct NotRendered(pub(crate) String);

const LEVELS: [&str; 5] = [
    "read",
    "write",
    "metadata_read",
    "metadata_write",
    "create_index",
];

/// `ClusterBlock.toXContent`.
fn block(out: &mut Vec<u8>, b: &ClusterBlock) {
    json::key(out, &b.id.to_string());
    out.push(b'{');
    if let Some(uuid) = &b.uuid {
        json::text(out, "uuid", uuid);
    }
    json::text(out, "description", &b.description);
    json::boolean(out, "retryable", b.retryable);
    if b.disable_state_persistence {
        json::boolean(out, "disable_state_persistence", true);
    }
    json::key(out, "levels");
    out.push(b'[');
    for (i, level) in b.levels.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        let name = usize::try_from(*level)
            .ok()
            .and_then(|l| LEVELS.get(l))
            .copied()
            .unwrap_or("unknown");
        json::string(out, name);
    }
    out.extend_from_slice(b"]}");
}

/// `"blocks":{...}`.
pub(crate) fn blocks(out: &mut Vec<u8>, state: &ClusterState) {
    json::key(out, "blocks");
    out.push(b'{');
    if !state.blocks.global.is_empty() {
        json::key(out, "global");
        out.push(b'{');
        for b in state.blocks.global.as_slice() {
            block(out, b);
        }
        out.push(b'}');
    }
    if !state.blocks.indices.is_empty() {
        json::key(out, "indices");
        out.push(b'{');
        let entries: Vec<_> = state.blocks.indices.iter().collect();
        let names: Vec<&str> = entries.iter().map(|(name, _)| name.as_str()).collect();
        for (index, set) in order(&names).into_iter().map(|i| entries[i]) {
            json::key(out, index);
            out.push(b'{');
            for b in set.as_slice() {
                block(out, b);
            }
            out.push(b'}');
        }
        out.push(b'}');
    }
    out.push(b'}');
}

fn address(a: &oss_transport::node::TransportAddress) -> String {
    std::net::SocketAddr::new(a.ip, u16::try_from(a.port).unwrap_or(0)).to_string()
}

/// `DiscoveryNode.toXContent`.
fn node(out: &mut Vec<u8>, n: &DiscoveryNode) {
    json::key(out, &n.id);
    out.push(b'{');
    json::text(out, "name", &n.name);
    json::text(out, "ephemeral_id", &n.ephemeral_id);
    json::text(out, "transport_address", &address(&n.address));
    if let Some(stream) = &n.stream_address {
        json::text(out, "stream_transport_address", &address(stream));
    }
    json::key(out, "attributes");
    out.push(b'{');
    for (k, v) in &n.attributes {
        json::text(out, k, v);
    }
    out.extend_from_slice(b"}}");
}

/// `"nodes":{...}`.
pub(crate) fn nodes(out: &mut Vec<u8>, state: &ClusterState) {
    json::key(out, "nodes");
    out.push(b'{');
    let all: Vec<&DiscoveryNode> = state.nodes.nodes.iter().map(|(_, n)| n).collect();
    let ids: Vec<&str> = all.iter().map(|n| n.id.as_str()).collect();
    for i in order(&ids) {
        node(out, all[i]);
    }
    out.push(b'}');
}

/// `"routing_table":{"indices":{...}}` over `routing`.
///
/// # Errors
///
/// A shard whose unassigned failure this node does not render.
pub(crate) fn routing_table(out: &mut Vec<u8>, routing: &Indices<'_>) -> Result<(), NotRendered> {
    json::key(out, "routing_table");
    out.extend_from_slice(b"{\"indices\":{");
    for &(name, index) in routing {
        json::key(out, name);
        out.extend_from_slice(b"{\"shards\":{");
        for (id, table) in index.shards.iter() {
            json::key(out, &id.to_string());
            out.push(b'[');
            for copy in &table.shards {
                shard(out, copy, &index.index.name, *id)?;
            }
            out.push(b']');
        }
        out.extend_from_slice(b"}}");
    }
    out.extend_from_slice(b"}}");
    Ok(())
}

/// A routing table's indices, in the order a Java node iterates them.
pub(crate) type Indices<'a> = Vec<(&'a str, &'a IndexRoutingTable)>;

/// `entries`, put in this order into a Java `RoutingTable.Builder`'s map,
/// in the order it iterates them.
pub(crate) fn indices<'a>(entries: Vec<(&'a str, &'a IndexRoutingTable)>) -> Indices<'a> {
    let names: Vec<&str> = entries.iter().map(|&(name, _)| name).collect();
    order(&names).into_iter().map(|i| entries[i]).collect()
}

/// The whole of `routing`, as a Java node iterates it.
pub(crate) fn all_indices(routing: &RoutingTable) -> Indices<'_> {
    indices(
        routing
            .indices
            .iter()
            .map(|(name, index)| (name.as_str(), &**index))
            .collect(),
    )
}

/// The relocation target of a relocating copy
/// (`ShardRouting.getTargetRelocatingShard`).
fn target(source: &ShardRouting) -> ShardRouting {
    // `AllocationId.newTargetRelocation`: no split children, no parent.
    let allocation_id = source.allocation_id.as_ref().map(|a| AllocationId {
        id: a.relocation_id.clone().unwrap_or_default(),
        relocation_id: Some(a.id.clone()),
        split_child_ids: None,
        parent_id: None,
    });
    // A search-only copy starts from an empty store, any other from a peer.
    let recovery = if source.search_only {
        RecoverySource::EmptyStore
    } else {
        RecoverySource::Peer
    };
    ShardRouting {
        current_node_id: source.relocating_node_id.clone(),
        relocating_node_id: source.current_node_id.clone(),
        primary: source.primary,
        search_only: source.search_only,
        state: state::INITIALIZING,
        recovery_source: Some(recovery),
        unassigned_info: source.unassigned_info.clone(),
        allocation_id,
        expected_shard_size: source.expected_shard_size,
    }
}

/// A copy on a node, with its index name and shard id; a relocation
/// target is built, every other copy borrowed.
type Copy<'a> = (Cow<'a, ShardRouting>, &'a str, i32);

/// A node's copies: primaries, then replicas (`BucketedShards`).
type Held<'a> = (&'a str, Vec<Copy<'a>>, Vec<Copy<'a>>);

/// `"routing_nodes":{...}` (`RoutingNodes` over `routing` and the data
/// nodes of `state`'s membership when `with_nodes`).
///
/// # Errors
///
/// A shard whose unassigned failure this node does not render.
pub(crate) fn routing_nodes<'a>(
    out: &mut Vec<u8>,
    state: &'a ClusterState,
    routing: &Indices<'a>,
    with_nodes: bool,
) -> Result<(), NotRendered> {
    // ALLOC: one entry a node and one a copy, borrowed but for relocation
    // targets, once a request.
    let mut by_node: Vec<Held<'a>> = Vec::new();
    let mut at: HashMap<&'a str, usize> = HashMap::new();
    if with_nodes {
        let all: Vec<&DiscoveryNode> = state.nodes.nodes.iter().map(|(_, n)| n).collect();
        let ids: Vec<&str> = all.iter().map(|n| n.id.as_str()).collect();
        let data: Vec<&str> = order(&ids)
            .into_iter()
            .filter(|&i| all[i].roles.iter().any(|r| r.can_contain_data))
            .map(|i| ids[i])
            .collect();
        for i in order(&data) {
            at.insert(data[i], by_node.len());
            by_node.push((data[i], Vec::new(), Vec::new()));
        }
    }
    let mut add = |node: &'a str, copy: Copy<'a>| {
        let i = *at.entry(node).or_insert_with(|| {
            by_node.push((node, Vec::new(), Vec::new()));
            by_node.len().saturating_sub(1)
        });
        let (_, primaries, replicas) = &mut by_node[i];
        if copy.0.primary {
            primaries.push(copy);
        } else {
            replicas.push(copy);
        }
    };
    json::key(out, "routing_nodes");
    out.push(b'{');
    json::key(out, "unassigned");
    out.push(b'[');
    for &(_, index) in routing {
        let name = index.index.name.as_str();
        for (id, table) in index.shards.iter() {
            for copy in &table.shards {
                match &copy.current_node_id {
                    Some(node) if copy.state != state::UNASSIGNED => {
                        add(node, (Cow::Borrowed(copy), name, *id));
                        if copy.state == state::RELOCATING
                            && let Some(to) = &copy.relocating_node_id
                        {
                            add(to, (Cow::Owned(target(copy)), name, *id));
                        }
                    }
                    _ => shard(out, copy, name, *id)?,
                }
            }
        }
    }
    out.push(b']');
    json::key(out, "nodes");
    out.push(b'{');
    let ids: Vec<&str> = by_node.iter().map(|&(n, _, _)| n).collect();
    for i in order(&ids) {
        let (node, primaries, replicas) = &by_node[i];
        json::key(out, node);
        out.push(b'[');
        for (copy, index, id) in primaries.iter().chain(replicas) {
            shard(out, copy, index, *id)?;
        }
        out.push(b']');
    }
    out.extend_from_slice(b"}}");
    Ok(())
}
