//! `ElectionStrategy`: whether join votes elect this node.
//!
//! Ported from `ElectionStrategy` at 3.10.0: a quorum of both the last
//! committed and the last accepted configuration, and whatever further
//! constraint a strategy adds. The stock default adds none.

use oss_stock_cluster_state::Set;
use oss_transport::node::DiscoveryNode;

use crate::voting::VoteCollection;

/// The local node's coordination terms an election is judged against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalTerms {
    /// The current term.
    pub current_term: i64,
    /// The last accepted state's term.
    pub accepted_term: i64,
    /// The last accepted state's version.
    pub accepted_version: i64,
}

/// An election strategy: a constraint added to the stock quorum rule,
/// which [`is_election_quorum`] applies.
pub trait ElectionStrategy {
    /// `satisfiesAdditionalQuorumConstraints`, asked only once the votes
    /// are a quorum of both configurations.
    fn satisfies_additional_constraints(
        &self,
        local: &DiscoveryNode,
        terms: LocalTerms,
        last_committed: &Set<String>,
        last_accepted: &Set<String>,
        votes: &VoteCollection,
    ) -> bool;
}

/// `ElectionStrategy.isElectionQuorum`, final in the Java: a strategy can
/// only add a constraint to the quorum of both configurations.
pub fn is_election_quorum(
    strategy: &impl ElectionStrategy,
    local: &DiscoveryNode,
    terms: LocalTerms,
    last_committed: &Set<String>,
    last_accepted: &Set<String>,
    votes: &VoteCollection,
) -> bool {
    votes.is_quorum(last_committed)
        && votes.is_quorum(last_accepted)
        && strategy.satisfies_additional_constraints(
            local,
            terms,
            last_committed,
            last_accepted,
            votes,
        )
}

/// `ElectionStrategy.DEFAULT_INSTANCE`: no further constraint.
#[derive(Debug, Clone, Copy, Default)]
pub struct DefaultElectionStrategy;

impl ElectionStrategy for DefaultElectionStrategy {
    fn satisfies_additional_constraints(
        &self,
        _local: &DiscoveryNode,
        _terms: LocalTerms,
        _last_committed: &Set<String>,
        _last_accepted: &Set<String>,
        _votes: &VoteCollection,
    ) -> bool {
        true
    }
}
