//! `PreVoteRequest` and `PreVoteResponse`
//! (`internal:cluster/request_pre_vote`) at wire 3.10.0.

use oss_transport::WireError;
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::{Input, Output, TaskId};

/// A candidate asks whether a peer would vote for it, before it moves
/// any term.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreVoteRequest {
    /// The parent task.
    pub parent: TaskId,
    /// The candidate.
    pub source: DiscoveryNode,
    /// The candidate's current term.
    pub current_term: i64,
}

impl PreVoteRequest {
    /// `PreVoteRequest.writeTo`.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        self.parent.write(out)?;
        self.source.write(out, false)?;
        out.long(self.current_term)
    }

    /// `new PreVoteRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        Ok(Self {
            parent: TaskId::read(input)?,
            source: DiscoveryNode::read(input)?,
            current_term: input.long("a pre-vote request")?,
        })
    }
}

/// A peer's answer: its current term and last accepted term and version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PreVoteResponse {
    /// The peer's current term.
    pub current_term: i64,
    /// Its last accepted state's term.
    pub last_accepted_term: i64,
    /// Its last accepted state's version (the metadata version at the Zen1
    /// term).
    pub last_accepted_version: i64,
}

impl PreVoteResponse {
    /// `PreVoteResponse.writeTo`.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        out.long(self.current_term)?;
        out.long(self.last_accepted_term)?;
        out.long(self.last_accepted_version)
    }

    /// `new PreVoteResponse(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a pre-vote response";
        Ok(Self {
            current_term: input.long(WHAT)?,
            last_accepted_term: input.long(WHAT)?,
            last_accepted_version: input.long(WHAT)?,
        })
    }
}
