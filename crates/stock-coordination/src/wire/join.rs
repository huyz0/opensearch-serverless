//! `Join`, `JoinRequest` and `StartJoinRequest`.

use oss_transport::WireError;
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::{Input, Output, TaskId};

use super::optional;

/// A vote for `target` as cluster manager in `term` (`Join`). Both nodes
/// are written with their attributes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Join {
    /// The voter: the node sending it.
    pub source: DiscoveryNode,
    /// The node voted for.
    pub target: DiscoveryNode,
    /// The term voted in.
    pub term: i64,
    /// The voter's last accepted term.
    pub last_accepted_term: i64,
    /// The voter's last accepted version.
    pub last_accepted_version: i64,
}

impl Join {
    /// `Join.writeTo`.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        self.source.write(out, true)?;
        self.target.write(out, true)?;
        out.long(self.term)?;
        out.long(self.last_accepted_term)?;
        out.long(self.last_accepted_version)
    }

    /// `new Join(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a join";
        Ok(Self {
            source: DiscoveryNode::read(input)?,
            target: DiscoveryNode::read(input)?,
            term: input.long(WHAT)?,
            last_accepted_term: input.long(WHAT)?,
            last_accepted_version: input.long(WHAT)?,
        })
    }

    /// Whether the vote is for `node` (`targetMatches`: by node id).
    pub fn targets(&self, node: &DiscoveryNode) -> bool {
        self.target.id == node.id
    }
}

/// `internal:cluster/coordination/join`: a node asks the cluster manager
/// to add it, with its vote when it has one for that manager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinRequest {
    /// The parent task.
    pub parent: TaskId,
    /// The joining node, written with its attributes.
    pub source: DiscoveryNode,
    /// The lowest term the joining node accepts.
    pub minimum_term: i64,
    /// Its vote, if it has one for the target in this term.
    pub join: Option<Join>,
}

impl JoinRequest {
    /// `JoinRequest.writeTo`.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        self.parent.write(out)?;
        self.source.write(out, true)?;
        out.long(self.minimum_term)?;
        match &self.join {
            None => out.bool(false),
            Some(join) => {
                out.bool(true)?;
                join.write(out)
            }
        }
    }

    /// `new JoinRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a join request";
        let parent = TaskId::read(input)?;
        let source = DiscoveryNode::read(input)?;
        let minimum_term = input.long(WHAT)?;
        let join = optional(input, WHAT, Join::read)?;
        Ok(Self {
            parent,
            source,
            minimum_term,
            join,
        })
    }

    /// `getTerm`: the larger of the minimum term and the vote's term.
    pub fn term(&self) -> i64 {
        self.minimum_term
            .max(self.join.as_ref().map_or(0, |join| join.term))
    }
}

/// `internal:cluster/coordination/start_join`: a cluster-manager-eligible
/// node asks for votes in a new term (an election, or an abdication).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartJoinRequest {
    /// The parent task.
    pub parent: TaskId,
    /// The node asking for votes, written with its attributes.
    pub source: DiscoveryNode,
    /// The new term.
    pub term: i64,
}

impl StartJoinRequest {
    /// `StartJoinRequest.writeTo`.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        self.parent.write(out)?;
        self.source.write(out, true)?;
        out.long(self.term)
    }

    /// `new StartJoinRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        Ok(Self {
            parent: TaskId::read(input)?,
            source: DiscoveryNode::read(input)?,
            term: input.long("a start-join request")?,
        })
    }
}
