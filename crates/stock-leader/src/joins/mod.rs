//! Node joins on the elected manager (`JoinTaskExecutor.execute` for a
//! manager already elected): each joining node is validated and added to
//! the state's nodes, and a joining cluster-manager-eligible node fills in
//! the id of a voting exclusion that named it before it had one.
//!
//! Electing this node (`becomeClusterManagerAndTrimConflictingNodes`) is
//! the caretaker's elected state, not a join task here. Auto-expanding
//! replicas and the post-join reroute are the host's, through
//! `oss-stock-allocation`, on the state this returns.

mod intake;
mod validate;

pub use intake::{ELECT_LEADER, JOIN_EXISTING_LEADER, JoinIntake, JoinStep, Role, Votes};
pub use validate::validate_join;

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::Set;
use oss_stock_cluster_state::metadata::coordination::VotingConfigExclusion;
use oss_stock_coordination::is_cluster_manager_eligible;
use oss_stock_coordination::wire::node_text;
use oss_transport::node::DiscoveryNode;

use crate::service::{BatchResult, NextState, TaskFailure};
use crate::tasks::Queued;

/// The id a voting exclusion carries until its node joins
/// (`VotingConfigExclusion.MISSING_VALUE_MARKER`).
pub const MISSING_ID: &str = "_absent_";

/// Why a join was refused: the Java exception's simple class name and its
/// message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinRefusal {
    /// `IllegalStateException`, `IllegalArgumentException` or
    /// `NodeDecommissionedException`.
    pub exception: &'static str,
    /// The message.
    pub message: String,
}

impl JoinRefusal {
    pub(crate) fn state(message: String) -> Self {
        Self {
            exception: "IllegalStateException",
            message,
        }
    }

    fn argument(message: String) -> Self {
        Self {
            exception: "IllegalArgumentException",
            message,
        }
    }
}

impl From<JoinRefusal> for TaskFailure {
    fn from(refusal: JoinRefusal) -> Self {
        TaskFailure::Exception {
            exception: refusal.exception,
            message: refusal.message,
        }
    }
}

/// A node asking to join (`JoinTaskExecutor.Task`).
#[derive(Debug, Clone, PartialEq)]
pub struct JoinTask {
    /// The joining node.
    pub node: DiscoveryNode,
    /// Why it joins, for the task's source.
    pub reason: String,
}

/// Runs a batch of joins over `state` on the manager `local_id`.
///
/// Not the elected manager in `state`, every task fails
/// `NotClusterManager`. A node already in the state with the same roles
/// succeeds as it is; any other is validated (the major version barrier
/// once the state is recovered, then [`validate_join`]) and added, unless
/// another node has its address or its id, each task refused with the
/// Java's exception. Leading, a batch always yields a state to publish,
/// changed or not, as the Java forces a publication so a joining node
/// finishes its join and follows this manager.
pub fn execute_joins(
    state: &ClusterState,
    local_id: &str,
    tasks: &[Queued<JoinTask>],
) -> BatchResult {
    if state.nodes.cluster_manager.as_deref() != Some(local_id) {
        return BatchResult {
            state: None,
            // ALLOC: one outcome per task of the batch.
            outcomes: tasks
                .iter()
                .map(|_| Err(TaskFailure::NotClusterManager))
                .collect(),
        };
    }
    let mut nodes = state.nodes.clone();
    let mut outcomes = Vec::with_capacity(tasks.len());
    // ALLOC: at most one entry per task of the batch.
    let mut joined_managers: Vec<(String, String)> = Vec::new();
    for task in tasks {
        let node = &task.task.node;
        let present = state
            .nodes
            .nodes
            .get(&node.id)
            .is_some_and(|n| same_with_roles(n, node));
        if present {
            outcomes.push(Ok(()));
            continue;
        }
        let added =
            validate::validate_new(node, state).and_then(|()| add_check(&nodes.nodes, node));
        match added {
            Ok(()) => {
                nodes.nodes.insert(node.id.clone(), node.clone());
                if is_cluster_manager_eligible(node) {
                    joined_managers.push((node.name.clone(), node.id.clone()));
                }
                outcomes.push(Ok(()));
            }
            Err(refusal) => outcomes.push(Err(refusal.into())),
        }
    }
    let mut next = state.clone();
    next.nodes = nodes;
    let exclusions = fill_exclusions(&state.metadata.coordination.exclusions, &joined_managers);
    let metadata_changed = exclusions != state.metadata.coordination.exclusions;
    next.metadata.coordination.exclusions = exclusions;
    BatchResult {
        state: Some(NextState {
            state: next,
            routing_changed: false,
            metadata_changed,
        }),
        outcomes,
    }
}

/// `nodeExistsWithSameRoles`: the same process with the same roles.
fn same_with_roles(existing: &DiscoveryNode, node: &DiscoveryNode) -> bool {
    existing.ephemeral_id == node.ephemeral_id && existing.roles == node.roles
}

/// `DiscoveryNodes.Builder.validateAdd`.
fn add_check(
    nodes: &oss_stock_cluster_state::Map<String, DiscoveryNode>,
    node: &DiscoveryNode,
) -> Result<(), JoinRefusal> {
    for (_, existing) in nodes.iter() {
        if existing.address == node.address && existing.id != node.id {
            return Err(JoinRefusal::argument(format!(
                "can't add node {}, found existing node {} with same address",
                node_text(node),
                node_text(existing)
            )));
        }
        if existing.id == node.id && existing.ephemeral_id != node.ephemeral_id {
            return Err(JoinRefusal::argument(format!(
                "can't add node {}, found existing node {} with the same id but is a different node instance",
                node_text(node),
                node_text(existing)
            )));
        }
    }
    Ok(())
}

/// A voting exclusion that named a node with no id yet takes the id of the
/// cluster-manager-eligible node of that name that joined, the last one of
/// that name when several did (the Java's map keeps the last put).
fn fill_exclusions(
    exclusions: &Set<VotingConfigExclusion>,
    joined: &[(String, String)],
) -> Set<VotingConfigExclusion> {
    if joined.is_empty() {
        return exclusions.clone();
    }
    // ALLOC: one entry per voting exclusion, which the state bounds.
    let filled = exclusions
        .as_slice()
        .iter()
        .map(|e| {
            let id = joined
                .iter()
                .rfind(|(name, _)| e.node_id == MISSING_ID && *name == e.node_name);
            match id {
                Some((_, id)) => VotingConfigExclusion {
                    node_id: id.clone(),
                    node_name: e.node_name.clone(),
                },
                None => e.clone(),
            }
        })
        .collect();
    Set::from_vec(filled)
}
