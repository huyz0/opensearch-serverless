//! The fault-detection pings: `FollowerCheckRequest` (the cluster manager
//! to each node) and `LeaderCheckRequest` (each node to the cluster
//! manager). Both are answered with an empty response.

use oss_transport::WireError;
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::{Input, Output, TaskId};

/// `internal:coordination/fault_detection/follower_check`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowerCheckRequest {
    /// The parent task.
    pub parent: TaskId,
    /// The cluster manager's term.
    pub term: i64,
    /// The cluster manager.
    pub sender: DiscoveryNode,
}

impl FollowerCheckRequest {
    /// `FollowerCheckRequest.writeTo`.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        self.parent.write(out)?;
        out.long(self.term)?;
        self.sender.write(out, false)
    }

    /// `new FollowerCheckRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        Ok(Self {
            parent: TaskId::read(input)?,
            term: input.long("a follower check")?,
            sender: DiscoveryNode::read(input)?,
        })
    }
}

/// `internal:coordination/fault_detection/leader_check`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaderCheckRequest {
    /// The parent task.
    pub parent: TaskId,
    /// The checking node.
    pub sender: DiscoveryNode,
}

impl LeaderCheckRequest {
    /// `LeaderCheckRequest.writeTo`.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        self.parent.write(out)?;
        self.sender.write(out, false)
    }

    /// `new LeaderCheckRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        Ok(Self {
            parent: TaskId::read(input)?,
            sender: DiscoveryNode::read(input)?,
        })
    }
}
