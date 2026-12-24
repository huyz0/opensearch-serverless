//! `PeersRequest` and `PeersResponse` (`internal:discovery/request_peers`).

use oss_transport::WireError;
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::{Input, Output, TaskId};

use super::{optional, read_nodes, write_nodes};

/// A node asks a peer whom it knows, telling it whom it knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeersRequest {
    /// The parent task.
    pub parent: TaskId,
    /// The asking node.
    pub source: DiscoveryNode,
    /// The cluster-manager-eligible peers it has found.
    pub known_peers: Vec<DiscoveryNode>,
}

impl PeersRequest {
    /// `PeersRequest.writeTo`.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        self.parent.write(out)?;
        self.source.write(out, false)?;
        write_nodes(out, &self.known_peers)
    }

    /// `new PeersRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        Ok(Self {
            parent: TaskId::read(input)?,
            source: DiscoveryNode::read(input)?,
            known_peers: read_nodes(input, "a peers request")?,
        })
    }
}

/// The answer: the cluster manager the peer follows (and then no peers),
/// or the peers it has found, and its current term.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeersResponse {
    /// The active cluster manager, if the peer has one.
    pub cluster_manager: Option<DiscoveryNode>,
    /// The cluster-manager-eligible peers it has found.
    pub known_peers: Vec<DiscoveryNode>,
    /// Its current term.
    pub term: i64,
}

impl PeersResponse {
    /// `PeersResponse.writeTo`.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        match &self.cluster_manager {
            None => out.bool(false)?,
            Some(node) => {
                out.bool(true)?;
                node.write(out, false)?;
            }
        }
        write_nodes(out, &self.known_peers)?;
        out.long(self.term)
    }

    /// `new PeersResponse(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a peers response";
        Ok(Self {
            cluster_manager: optional(input, WHAT, DiscoveryNode::read)?,
            known_peers: read_nodes(input, WHAT)?,
            term: input.long(WHAT)?,
        })
    }
}
