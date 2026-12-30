//! Who a Rust cluster manager may hand the role to (the candidate filter of
//! `CoordinatorPublication.onSuccess`, with `nodeMayWinElection`).
//!
//! A candidate is a cluster-manager-eligible node that completed the
//! publication, may win an election in the committed state (it is in a
//! voting configuration or not excluded), and would win the next term's
//! election if every completed node voted for it. A Rust manager, the
//! caretaker or the full leader, never hands the role to another Rust
//! manager, which would hand it on in turn.
//!
//! The Java leader abdicates only when it may not win an election itself
//! (`localNodeMayWinElection`); a caller decides that, and this filter
//! leaves the local node out.

use oss_stock_cluster_state::ClusterState;
use oss_stock_coordination::is_cluster_manager_eligible;
use oss_stock_coordination::wire::Join;
use oss_transport::node::DiscoveryNode;

use crate::strategy::{ElectionStrategy, LocalTerms, is_election_quorum};
use crate::voting::VoteCollection;

/// The node attribute key a Rust cluster manager announces.
pub const RUST_MANAGER_KEY: &str = "oss_cluster_manager";
/// The attribute a Rust caretaker announces.
pub const CARETAKER_ATTRIBUTE: (&str, &str) = (RUST_MANAGER_KEY, "caretaker");
/// The attribute a Rust full leader announces.
pub const LEADER_ATTRIBUTE: (&str, &str) = (RUST_MANAGER_KEY, "leader");

/// Whether `node` announces itself a Rust cluster manager, a caretaker or
/// a full leader.
pub fn is_rust_manager(node: &DiscoveryNode) -> bool {
    node.attributes.iter().any(|(key, value)| {
        key == RUST_MANAGER_KEY && (value == CARETAKER_ATTRIBUTE.1 || value == LEADER_ATTRIBUTE.1)
    })
}

/// `nodeMayWinElection`: `node` is in the committed or the accepted voting
/// configuration of `state`, or no voting exclusion names it.
pub fn may_win_election(state: &ClusterState, node: &DiscoveryNode) -> bool {
    let coordination = &state.metadata.coordination;
    coordination.last_committed.contains(&node.id)
        || coordination.last_accepted.contains(&node.id)
        || !coordination
            .exclusions
            .as_slice()
            .iter()
            .any(|e| e.node_id == node.id)
}

/// The nodes of `completed` the role may go to after a publication of the
/// committed `state` by `local`, in `completed`'s order: eligible, not a
/// Rust manager, not `local`, may win an election, and would have an
/// election quorum in the next term from the votes of every completed node.
pub fn abdication_candidates<'a>(
    state: &ClusterState,
    completed: &'a [DiscoveryNode],
    local: &DiscoveryNode,
    strategy: &impl ElectionStrategy,
) -> Vec<&'a DiscoveryNode> {
    let term = state.metadata.coordination.term;
    let future = term.saturating_add(1);
    // ALLOC: one reference per completed node at most.
    completed
        .iter()
        .filter(|node| node.id != local.id && is_cluster_manager_eligible(node))
        .filter(|node| !is_rust_manager(node) && may_win_election(state, node))
        .filter(|node| {
            // ALLOC: one vote per completed node, each a clone of the voter
            // and the candidate: completed squared nodes over the filter,
            // as the Java's, once per publication that abdicates.
            let mut votes = VoteCollection::new();
            for voter in completed {
                votes.add_join_vote(&Join {
                    source: voter.clone(),
                    target: (*node).clone(),
                    term: future,
                    last_accepted_term: term,
                    last_accepted_version: state.version,
                });
            }
            let coordination = &state.metadata.coordination;
            is_election_quorum(
                strategy,
                node,
                LocalTerms {
                    current_term: future,
                    accepted_term: term,
                    accepted_version: state.version,
                },
                &coordination.last_committed,
                &coordination.last_accepted,
                &votes,
            )
        })
        .collect()
}
