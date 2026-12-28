//! Voting configurations' quorums and the votes an election or a
//! publication collects.
//!
//! Ported from `CoordinationMetadata.VotingConfiguration.hasQuorum` and
//! `CoordinationState.VoteCollection` at 3.10.0. A configuration is the
//! cluster-state model's set of node ids.

use oss_stock_cluster_state::Set;
use oss_stock_coordination::is_cluster_manager_eligible;
use oss_stock_coordination::wire::Join;
use oss_transport::node::DiscoveryNode;

/// `VotingConfiguration.hasQuorum`: more than half of `configuration`'s
/// ids are among `votes`. An empty configuration never has a quorum.
pub fn has_quorum<'a>(configuration: &Set<String>, votes: impl Fn(&str) -> bool + 'a) -> bool {
    let present = configuration
        .as_slice()
        .iter()
        .filter(|id| votes(id))
        .count();
    present.saturating_mul(2) > configuration.len()
}

/// `VoteCollection`: one vote per cluster-manager-eligible node, and the
/// joins that carried them.
#[derive(Debug, Clone, Default)]
pub struct VoteCollection {
    nodes: Vec<DiscoveryNode>,
    joins: Vec<Join>,
}

impl VoteCollection {
    /// An empty collection.
    pub fn new() -> Self {
        Self::default()
    }

    /// `addVote`: counts `source` once by node id, and only when it is
    /// cluster-manager-eligible. Whether it was added.
    pub fn add_vote(&mut self, source: &DiscoveryNode) -> bool {
        if !is_cluster_manager_eligible(source) {
            return false;
        }
        // A repeat vote replaces the node kept, as the Java's map put does.
        if let Some(kept) = self.nodes.iter_mut().find(|n| n.id == source.id) {
            // ALLOC: one node copy per repeated vote.
            *kept = source.clone();
            return false;
        }
        // ALLOC: one entry per distinct eligible node that votes, a handful.
        self.nodes.push(source.clone());
        true
    }

    /// `addJoinVote`: counts the join's source and keeps the join when its
    /// vote was new.
    pub fn add_join_vote(&mut self, join: &Join) -> bool {
        let added = self.add_vote(&join.source);
        if added {
            // ALLOC: one join per vote added above.
            self.joins.push(join.clone());
        }
        added
    }

    /// `isQuorum`: the votes are a quorum of `configuration`.
    pub fn is_quorum(&self, configuration: &Set<String>) -> bool {
        has_quorum(configuration, |id| self.nodes.iter().any(|n| n.id == id))
    }

    /// `containsVoteFor`: by node id.
    pub fn contains_vote_for(&self, node: &DiscoveryNode) -> bool {
        self.nodes.iter().any(|n| n.id == node.id)
    }

    /// Whether no vote is counted.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// The voters, in the order they voted.
    pub fn nodes(&self) -> &[DiscoveryNode] {
        &self.nodes
    }

    /// The joins that carried the votes.
    pub fn joins(&self) -> &[Join] {
        &self.joins
    }
}
