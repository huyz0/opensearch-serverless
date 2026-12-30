//! The voting configuration the elected manager moves to as
//! cluster-manager-eligible nodes join and leave (`Reconfigurator` and
//! `Coordinator.improveConfiguration`).
//!
//! The best configuration holds this manager, then live nodes, then nodes
//! already in it, each group by id, as many as the largest odd number of
//! live candidates, and at least: with
//! `cluster.auto_shrink_voting_configuration`, three when three or more
//! non-retired nodes of the current configuration remain, else one;
//! without it, as many as those non-retired nodes. Excluded nodes and
//! nodes no longer eligible are retired. The new configuration is
//! taken only if the live nodes are a quorum of it.

use oss_stock_cluster_state::{ClusterState, Set};
use oss_stock_coordination::is_cluster_manager_eligible;
use oss_stock_manager::voting::has_quorum;
use oss_transport::node::DiscoveryNode;

/// A candidate for the configuration (`VotingConfigNode`).
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Candidate<'a> {
    /// Sorted first: this manager, then live ones, then ones in the
    /// configuration (each `false` sorts before `true`, so these are
    /// negated), then by id.
    not_manager: bool,
    not_live: bool,
    not_in_config: bool,
    id: &'a str,
}

/// `Reconfigurator.reconfigure`: the configuration for the eligible
/// `live` nodes (this manager among them) with the `retired` ids left
/// out, or `current` when the live nodes are no quorum of the better one.
/// A node id counts once, as in the Java's set.
pub fn reconfigure(
    live: &[&DiscoveryNode],
    retired: &[String],
    manager_id: &str,
    current: &Set<String>,
    auto_shrink: bool,
) -> Set<String> {
    debug_assert!(
        live.iter().any(|n| n.id == manager_id),
        "the manager is live"
    );
    let is_retired = |id: &str| retired.iter().any(|r| r == id);
    let in_config = |id: &str| current.as_slice().iter().any(|c| c == id);
    let live_ids = || {
        live.iter()
            .filter(|n| is_cluster_manager_eligible(n))
            .map(|n| n.id.as_str())
    };
    // ALLOC: one candidate per live node and per configuration entry.
    let mut candidates: Vec<Candidate<'_>> = live_ids()
        .filter(|id| !is_retired(id))
        .map(|id| Candidate {
            not_manager: id != manager_id,
            not_live: false,
            not_in_config: !in_config(id),
            id,
        })
        .collect();
    let gone = current
        .as_slice()
        .iter()
        .map(String::as_str)
        .filter(|id| !live_ids().any(|l| l == *id) && !is_retired(id));
    candidates.extend(gone.map(|id| Candidate {
        not_manager: true,
        not_live: true,
        not_in_config: false,
        id,
    }));
    candidates.sort();
    candidates.dedup_by(|a, b| a.id == b.id);
    let in_config_count = candidates.iter().filter(|c| !c.not_in_config).count();
    let minimum = match (auto_shrink, in_config_count < 3) {
        (true, true) => 1,
        (true, false) => 3,
        (false, _) => in_config_count,
    };
    let live_count = candidates.iter().filter(|c| !c.not_live).count();
    let target = round_down_to_odd(live_count).max(minimum);
    let config: Set<String> = Set::from_vec(
        candidates
            .iter()
            .take(target)
            .map(|c| c.id.to_owned())
            .collect(),
    );
    if has_quorum(&config, |id| live_ids().any(|l| l == id)) {
        config
    } else {
        current.clone()
    }
}

/// `improveConfiguration`: `state` with its accepted configuration moved
/// to the better one for the eligible nodes that voted for this manager
/// (`has_vote`: the coordination state's `contains_join_vote_for`), or
/// `None` when it stays. Voting
/// exclusions and nodes no longer eligible that are still in the
/// configuration are retired.
pub fn improve_configuration(
    state: &ClusterState,
    local: &DiscoveryNode,
    has_vote: impl Fn(&DiscoveryNode) -> bool,
    auto_shrink: bool,
) -> Option<ClusterState> {
    let coordination = &state.metadata.coordination;
    let nodes = || state.nodes.nodes.iter().map(|(_, n)| n);
    // The Java also retires those in the committed configuration only,
    // which changes nothing: only the accepted one is reconfigured.
    let in_a_config = |id: &String| coordination.last_accepted.contains(id);
    // ALLOC: one id per exclusion and per node no longer eligible.
    let retired: Vec<String> = nodes()
        .filter(|n| !is_cluster_manager_eligible(n) && in_a_config(&n.id))
        .map(|n| n.id.clone())
        .chain(
            coordination
                .exclusions
                .as_slice()
                .iter()
                .map(|e| e.node_id.clone()),
        )
        .collect();
    // ALLOC: one entry per eligible node.
    let live: Vec<&DiscoveryNode> = nodes()
        .filter(|n| is_cluster_manager_eligible(n) && has_vote(n) && !is_zen1(n))
        .collect();
    let config = reconfigure(
        &live,
        &retired,
        &local.id,
        &coordination.last_accepted,
        auto_shrink,
    );
    if config == coordination.last_accepted {
        return None;
    }
    debug_assert!(
        has_quorum(&config, |id| nodes().any(|n| n.id == id && has_vote(n))),
        "the votes are a quorum of the new configuration"
    );
    let mut next = state.clone();
    next.metadata.coordination.last_accepted = config;
    Some(next)
}

/// `isZen1Node`: the `zen1` attribute is `true`.
fn is_zen1(node: &DiscoveryNode) -> bool {
    node.attributes
        .iter()
        .any(|(key, value)| key == "zen1" && value == "true")
}

/// `roundDownToOdd`.
fn round_down_to_odd(size: usize) -> usize {
    if size % 2 == 0 {
        size.saturating_sub(1)
    } else {
        size
    }
}
