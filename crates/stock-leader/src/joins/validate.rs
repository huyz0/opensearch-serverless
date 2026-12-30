//! The built-in join validators (`JoinTaskExecutor.addBuiltInJoinValidators`
//! and the checks `JoinTaskExecutor.execute` runs per joining node).
//!
//! A stock cluster led from Rust runs one wire version, 3.10.0, which is
//! the only one the transport accepts (`WireVersion::ACCEPTED`); version
//! compatibility here is equality, and the cluster's lowest and highest
//! versions are taken from the state before the batch. Both must change
//! together with the accepted versions. A node at any other version is
//! refused in the Java's words.
//!
//! Remote-store and remote-publication nodes (`isRemoteStoreNode`,
//! `isRemoteStatePublicationEnabled`) are refused, and so is every join to
//! a state that holds one: this manager publishes over the transport only
//! and keeps no repository metadata for them.

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::customs::routing::Decommission;
use oss_stock_cluster_state::metadata::Metadata;
use oss_stock_coordination::wire::node_text;
use oss_transport::node::DiscoveryNode;
use oss_transport::version::WireVersion;

use super::JoinRefusal;

/// The setting holding the version an index was created at.
const CREATED: &str = "index.version.created";

/// `minimumIndexCompatibilityVersion` of a 3.x node: 2.0.0.
const MIN_INDEX_COMPAT: WireVersion = WireVersion::from_id(2_000_099);

/// The id of `STATE_NOT_RECOVERED_BLOCK`.
const STATE_NOT_RECOVERED: i32 = 1;

/// The prefixes of remote repository attributes (`RemoteStoreNodeAttribute`).
const REMOTE_PREFIXES: [&str; 2] = ["remote_store", "remote_publication"];

/// The decommission statuses under which a node with the decommissioned
/// attribute may not join (`DecommissionHelper.nodeCommissioned`).
const DECOMMISSIONING: [&str; 3] = ["in_progress", "successful", "draining"];

/// The built-in validators a join and a join validation run: node versions,
/// index versions, decommissioning, remote store.
///
/// # Errors
///
/// The refusal, in the Java's words where it has them.
pub fn validate_join(node: &DiscoveryNode, state: &ClusterState) -> Result<(), JoinRefusal> {
    nodes_compatible(node, state)?;
    indices_compatible(node.version, &state.metadata)?;
    commissioned(node, &state.metadata)
}

/// The checks `execute` runs on a node not yet in the cluster: the major
/// version barrier once the state is recovered, then the validators.
///
/// # Errors
///
/// The first refusal.
pub(super) fn validate_new(node: &DiscoveryNode, state: &ClusterState) -> Result<(), JoinRefusal> {
    if recovered(state) {
        major_barrier(node.version, min_version(state))?;
    }
    validate_join(node, state)
}

/// Whether the state has no `STATE_NOT_RECOVERED` block.
fn recovered(state: &ClusterState) -> bool {
    !state
        .blocks
        .global
        .as_slice()
        .iter()
        .any(|b| b.id == STATE_NOT_RECOVERED)
}

fn min_version(state: &ClusterState) -> WireVersion {
    let ids = state.nodes.nodes.iter().map(|(_, n)| n.version.id());
    WireVersion::from_id(ids.min().unwrap_or(WireVersion::SHELL.id()))
}

fn max_version(state: &ClusterState) -> WireVersion {
    let ids = state.nodes.nodes.iter().map(|(_, n)| n.version.id());
    WireVersion::from_id(ids.max().unwrap_or(WireVersion::SHELL.id()))
}

/// `Version.isCompatible` among the versions this node speaks: equal and
/// accepted.
fn compatible(a: WireVersion, b: WireVersion) -> bool {
    a == b && a.accepted()
}

/// `ensureMajorVersionBarrier`.
fn major_barrier(joining: WireVersion, min: WireVersion) -> Result<(), JoinRefusal> {
    let major = |v: WireVersion| v.id() / 1_000_000;
    if major(joining) < major(min) {
        return Err(JoinRefusal::state(format!(
            "node version [{joining}] is not supported. All nodes in the cluster are of a higher major [{}].",
            major(min)
        )));
    }
    Ok(())
}

/// Whether `node` has an attribute `<prefix>.<suffix>` for either prefix.
fn has_repository(node: &DiscoveryNode, suffix: &str) -> bool {
    node.attributes.iter().any(|(key, _)| {
        REMOTE_PREFIXES
            .iter()
            .any(|p| key.strip_prefix(p).and_then(|k| k.strip_prefix('.')) == Some(suffix))
    })
}

/// `isRemoteStoreNode || isRemoteStatePublicationEnabled`.
fn is_remote(node: &DiscoveryNode) -> bool {
    has_repository(node, "state.repository")
        && (has_repository(node, "segment.repository")
            || has_repository(node, "routing_table.repository"))
}

/// `ensureNodesCompatibility`, then the remote-store refusals.
fn nodes_compatible(node: &DiscoveryNode, state: &ClusterState) -> Result<(), JoinRefusal> {
    let joining = node.version;
    let max = max_version(state);
    if !compatible(joining, max) {
        return Err(JoinRefusal::state(format!(
            "node version [{joining}] is not supported. The cluster contains nodes with version [{max}], which is incompatible."
        )));
    }
    let min = min_version(state);
    if !compatible(joining, min) {
        return Err(JoinRefusal::state(format!(
            "node version [{joining}] is not supported.The cluster contains nodes with version [{min}], which is incompatible."
        )));
    }
    if is_remote(node) {
        return Err(JoinRefusal::state(format!(
            "node {} is a remote-store or remote-publication node, which a Rust cluster manager does not lead",
            node_text(node)
        )));
    }
    if let Some((_, remote)) = state.nodes.nodes.iter().find(|(_, n)| is_remote(n)) {
        return Err(JoinRefusal::state(format!(
            "the cluster holds the remote-store or remote-publication node {}, which a Rust cluster manager does not lead",
            node_text(remote)
        )));
    }
    Ok(())
}

/// `ensureIndexCompatibility`: every index, open or closed, was created at
/// a version the node reads. The setting holds the version id as the wire
/// writes it (masked), as `Version.id` does.
fn indices_compatible(version: WireVersion, metadata: &Metadata) -> Result<(), JoinRefusal> {
    for (_, index) in metadata.indices.iter() {
        let uuid = index.settings.get("index.uuid").unwrap_or("_na_");
        let name = format!("[{}/{uuid}]", index.name);
        let created = index
            .settings
            .get(CREATED)
            .and_then(|id| id.parse::<u32>().ok());
        let Some(created) = created.map(WireVersion::from_wire_id) else {
            return Err(JoinRefusal::state(format!(
                "index {name} has no readable [{CREATED}]"
            )));
        };
        if created.id() > version.id() {
            return Err(JoinRefusal::state(format!(
                "index {name} version not supported: {created} the node version is: {version}"
            )));
        }
        if created.id() < MIN_INDEX_COMPAT.id() {
            return Err(JoinRefusal::state(format!(
                "index {name} version not supported: {created} minimum compatible index version is: {MIN_INDEX_COMPAT}"
            )));
        }
    }
    Ok(())
}

/// `ensureNodeCommissioned`.
fn commissioned(node: &DiscoveryNode, metadata: &Metadata) -> Result<(), JoinRefusal> {
    let decommission = metadata
        .customs
        .get(<Decommission as oss_stock_cluster_state::customs::value::Value>::NAME)
        .and_then(|c| c.as_any().downcast_ref::<Decommission>());
    let Some(decommission) = decommission else {
        return Ok(());
    };
    let has = node
        .attributes
        .iter()
        .any(|(key, value)| *key == decommission.attribute && *value == decommission.value);
    if has && DECOMMISSIONING.contains(&decommission.status.as_str()) {
        return Err(JoinRefusal {
            exception: "NodeDecommissionedException",
            message: format!(
                "node [{}] has decommissioned attribute [{}] with current status of decommissioning [{}]",
                node_text(node),
                format_args!(
                    "DecommissionAttribute{{attributeName='{}', attributeValue='{}'}}",
                    decommission.attribute, decommission.value
                ),
                decommission.status
            ),
        });
    }
    Ok(())
}
