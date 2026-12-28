//! What the caretaker asks its host to do.

use oss_stock_cluster_state::ClusterState;
use oss_stock_coordination::wire::{ApplyCommitRequest, Join, StartJoinRequest};
use oss_transport::node::DiscoveryNode;

use crate::prevote::PreVoteRequest;

/// One thing for the host to do, in order.
#[derive(Debug, Clone)]
pub enum Effect {
    /// Send a pre-vote request.
    PreVote {
        /// The addressee.
        to: DiscoveryNode,
        /// The request.
        request: Box<PreVoteRequest>,
    },
    /// Send a start-join request.
    StartJoin {
        /// The addressee.
        to: DiscoveryNode,
        /// The request.
        request: Box<StartJoinRequest>,
    },
    /// Send a vote: a join request carrying it.
    Join {
        /// The node voted for.
        to: DiscoveryNode,
        /// The vote.
        join: Box<Join>,
    },
    /// Publish a whole state to each node; answers go to
    /// `Caretaker::publish_response`.
    Publish {
        /// The addressees.
        to: Vec<DiscoveryNode>,
        /// The state.
        state: Box<ClusterState>,
    },
    /// Send a commit to each node.
    Commit {
        /// The addressees.
        to: Vec<DiscoveryNode>,
        /// The commit.
        commit: Box<ApplyCommitRequest>,
    },
    /// Joiners left out of the published state: each conflicts with a
    /// known node; the next manager settles them.
    ConflictingJoiners(Vec<DiscoveryNode>),
    /// The role was handed to `to` for `term`; the caretaker holds off
    /// standing until it follows a manager.
    Abdicated {
        /// The new manager.
        to: Box<DiscoveryNode>,
        /// Its term.
        term: i64,
    },
    /// No Java manager-eligible node was in the state: the caretaker
    /// stays the manager of what it published.
    NoAbdicationTarget,
}
