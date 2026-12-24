//! The nodes of the cluster and which is the cluster manager.
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/node/DiscoveryNodes.java`
//! at 3.10.0; a node itself is `oss_transport::node::DiscoveryNode`.

use oss_transport::node::DiscoveryNode;
use oss_transport::stream::{Input, Output};

use crate::error::StateError;
use crate::map::Map;

const WHAT: &str = "discovery nodes";

/// `DiscoveryNodes`, as a cluster state carries them.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DiscoveryNodes {
    /// The elected cluster manager's node id, when there is one.
    pub cluster_manager: Option<String>,
    /// The nodes by id, in wire order.
    pub nodes: Map<String, DiscoveryNode>,
}

impl DiscoveryNodes {
    /// `DiscoveryNodes.readFrom`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        let cluster_manager = input.optional_string(WHAT)?;
        // A node is at least five strings, an address and a version.
        let count = input.count(16, WHAT)?;
        let mut nodes = Map::new();
        for _ in 0..count {
            let node = DiscoveryNode::read(input)?;
            nodes.insert(node.id.clone(), node);
        }
        Ok(Self {
            cluster_manager,
            nodes,
        })
    }

    /// `writeToWithAttribute`: a cluster state writes nodes with their
    /// attributes.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.optional_string(self.cluster_manager.as_deref())?;
        out.count(self.nodes.len())?;
        for (_, node) in self.nodes.iter() {
            node.write(out, true)?;
        }
        Ok(())
    }
}
