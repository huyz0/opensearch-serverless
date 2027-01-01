//! What the leader asks of its host, and the values it takes and gives
//! back.

use std::sync::Arc;

use oss_stock_cluster_state::ClusterState;
use oss_stock_coordination::settings::{CheckSettings, CoordinationSettings};
use oss_stock_coordination::wire::{ApplyCommitRequest, Join, JoinRequest, StartJoinRequest};
use oss_stock_manager::CoordinationState;
use oss_stock_wire::cluster_shard::{FailedShardEntry, StartedShardEntry};
use oss_transport::node::DiscoveryNode;

use crate::followers::CheckId;
use crate::joins::JoinTask;
use crate::publication::Form;

use super::admin::AdminOp;
use super::mapping::MappingTask;
use crate::service::TaskFailure;
use crate::tasks::Priority;

/// One thing for the host to do or hear, in order.
#[derive(Debug)]
pub enum Effect<C> {
    /// Ask the joining node to validate [`super::Leader::state`]
    /// (`join/validate_compressed` with [`crate::ValidationBody`]), then
    /// call [`super::Leader::join_validated`].
    Validate {
        /// The request's call.
        call: C,
        /// The request, handed back with the answer.
        request: Box<JoinRequest>,
    },
    /// Answer a join request.
    JoinAnswer {
        /// The request's call.
        call: C,
        /// Joined, or why not.
        result: Result<(), TaskFailure>,
    },
    /// Send the state of the publication at `version` to a node, whole or
    /// as a diff ([`super::Leader::publishing`] gives both states).
    Publish {
        /// The addressee.
        to: DiscoveryNode,
        /// The published state's version.
        version: i64,
        /// Whole or a diff.
        form: Form,
    },
    /// Send the commit of the publication at `version` to a node.
    Commit {
        /// The addressee.
        to: DiscoveryNode,
        /// The published state's version.
        version: i64,
        /// The commit.
        commit: Box<ApplyCommitRequest>,
    },
    /// A publish quorum accepted the state at `version`.
    Committed {
        /// The published state's version.
        version: i64,
        /// Milliseconds since the publication started.
        elapsed_ms: u64,
    },
    /// A node other than this one applied the state at `version`, or
    /// dropped out of its publication with the error.
    NodeAck {
        /// The node.
        node: DiscoveryNode,
        /// The published state's version.
        version: i64,
        /// Why it dropped out, if it did.
        error: Option<String>,
    },
    /// The publication at `version` committed and this node accepted
    /// it: apply the state, then call [`super::Leader::applied`] (or
    /// [`super::Leader::apply_failed`]).
    Apply {
        /// The state's version.
        version: i64,
        /// The state.
        state: Arc<ClusterState>,
    },
    /// Send a start-join request (abdication).
    StartJoin {
        /// The addressee.
        to: DiscoveryNode,
        /// The request.
        request: Box<StartJoinRequest>,
    },
    /// Send this node's vote to the node it abdicated to: a join request
    /// from this node with the vote's term as its minimum term. The answer
    /// is the follower's, as the leader steps down right after.
    Join {
        /// The node voted for.
        to: DiscoveryNode,
        /// The vote.
        join: Box<Join>,
    },
    /// The role was handed to `to` for `term`.
    Abdicated {
        /// The new manager.
        to: Box<DiscoveryNode>,
        /// Its term.
        term: i64,
    },
    /// Send `internal:coordination/fault_detection/follower_check` to a
    /// node, then call [`super::Leader::follower_check_answered`] once.
    FollowerCheck {
        /// The check.
        id: CheckId,
        /// The node checked.
        to: Box<DiscoveryNode>,
        /// This manager's term.
        term: i64,
        /// How long to wait for the answer.
        timeout_ms: u64,
    },
    /// Answer a shard-failed request: empty, or its failure. The Java's
    /// `NoLongerPrimaryShardException` names the request's shard, which
    /// the host keeps with the call to write it.
    ShardFailedAnswer {
        /// The request's call.
        call: C,
        /// Done, or why not.
        result: Result<(), TaskFailure>,
    },
    /// Answer a metadata task ([`super::Leader::admin`]): acknowledged by
    /// every node in time or not, or why it failed.
    AdminAnswer {
        /// The request's call.
        call: C,
        /// Whether every node acknowledged, or why it failed.
        result: Result<bool, TaskFailure>,
    },
    /// Answer a mapping update: whether every node acknowledged it within
    /// its ack timeout, or its failure.
    MappingAnswer {
        /// The request's call.
        call: C,
        /// Acknowledged or not, or why it failed.
        result: Result<bool, MappingFailure>,
    },
    /// A node removal, reroute or shard start failed, or a shard start
    /// found the queue full, for the host's log at error level
    /// (`unexpected failure during [source]`).
    TaskFailed {
        /// The task's source.
        source: String,
        /// The failure.
        failure: TaskFailure,
    },
    /// This node no longer leads (`becomeCandidate`): the host takes the
    /// coordination state back ([`super::Leader::into_handback`]) and
    /// stands again or follows.
    SteppedDown {
        /// Why.
        reason: String,
    },
    /// A write of the coordination state failed: nothing may be answered
    /// from it; the host drops the leader and reopens the persisted state.
    Halted {
        /// The failure.
        error: String,
    },
}

/// The cluster-state update tasks the leader runs.
#[derive(Debug)]
pub enum LeaderTask<C> {
    /// A node joining, answered on `call` once its state is applied.
    Join {
        /// The join request's call.
        call: C,
        /// The task.
        task: Box<JoinTask>,
    },
    /// Move the voting configuration (`reconfigure`).
    Reconfigure,
    /// Remove a node that failed its checks or left
    /// (`NodeRemovalClusterStateTaskExecutor.Task`).
    NodeLeft {
        /// The node.
        node: Box<DiscoveryNode>,
        /// Why.
        reason: String,
    },
    /// A batched reroute; only the pending generation's task reroutes.
    Reroute {
        /// The request's generation.
        generation: u64,
        /// Why.
        reason: String,
    },
    /// A copy started on its data node (`StartedShardEntry`).
    ShardStarted {
        /// The request.
        entry: Box<StartedShardEntry>,
    },
    /// A copy failed on its data node (`FailedShardEntry`), answered on
    /// `call` once its state is applied.
    ShardFailed {
        /// The request's call.
        call: C,
        /// The request.
        entry: Box<FailedShardEntry>,
    },
    /// A mapping update (`PutMappingClusterStateUpdateRequest`), answered
    /// with [`Effect::MappingAnswer`] by its ack id.
    PutMapping {
        /// The id its call is kept under until answered.
        ack: u64,
        /// The update.
        task: Box<MappingTask>,
    },
    /// A metadata change, answered with [`Effect::AdminAnswer`] by its ack
    /// id.
    Admin {
        /// The id its call is kept under until answered.
        ack: u64,
        /// The change.
        op: Box<AdminOp>,
    },
}

/// Why a mapping update failed.
#[derive(Debug, Clone, PartialEq)]
pub enum MappingFailure {
    /// As any task fails, or with the Java exception its checks throw.
    Task(TaskFailure),
    /// The merge's exception, with its causes, or this port's refusal
    /// ([`oss_stock_mapping::Kind::Unsupported`]).
    Mapping(oss_stock_mapping::Failure),
}

/// The batching key of a [`LeaderTask`], naming its executor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TaskKey {
    /// `JoinTaskExecutor`.
    Join,
    /// The reconfiguration task.
    Reconfigure,
    /// `NodeRemovalClusterStateTaskExecutor`.
    NodeLeft,
    /// `BatchedRerouteService`'s task.
    Reroute,
    /// `ShardStartedClusterStateTaskExecutor`.
    ShardStarted,
    /// `ShardFailedClusterStateTaskExecutor`.
    ShardFailed,
    /// `MetadataMappingService.PutMappingExecutor`.
    PutMapping,
    /// A task with an executor of its own, as the Java's metadata services
    /// submit theirs: each number names one task.
    Unbatched(u64),
}

/// The leader's dynamic settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeaderSettings {
    /// `cluster.publish.timeout`, in milliseconds (30 s).
    pub publish_timeout_ms: u64,
    /// `cluster.auto_shrink_voting_configuration` (on).
    pub auto_shrink: bool,
    /// `cluster.fault_detection.follower_check.*` (1 s, 10 s, 3; the
    /// retry count is read once).
    pub follower_check: CheckSettings,
    /// `cluster.follower_lag.timeout`, in milliseconds (90 s).
    pub lag_timeout_ms: u64,
    /// `cluster.routing.allocation.shard_state.reroute.priority`: the
    /// priority of the reroute a shard-started or shard-failed batch asks
    /// for once published (`NORMAL`; the host refuses any but `NORMAL`,
    /// `HIGH` and `URGENT`, as the Java's parser does).
    pub shard_state_reroute_priority: Priority,
}

impl Default for LeaderSettings {
    fn default() -> Self {
        Self {
            publish_timeout_ms: 30_000,
            auto_shrink: true,
            follower_check: CoordinationSettings::default().follower_check,
            lag_timeout_ms: 90_000,
            shard_state_reroute_priority: Priority::Normal,
        }
    }
}

/// The node's memory budget as the leader uses it: room for each state it
/// publishes, which it also persists, is reserved before publishing.
pub trait StateBudget {
    /// Reserves room for `state`, published and persisted.
    ///
    /// # Errors
    ///
    /// Why there is no room; the batch fails `FailedToCommit` and the
    /// leader goes on.
    fn reserve(&mut self, state: &ClusterState) -> Result<(), String>;

    /// The state at `version` no longer needs its room: a newer applied
    /// state replaced it, or its publication failed. A copy can outlive
    /// this for a while (the coordination state's last accepted, the last
    /// finished publication's previous state), so a reservation covers
    /// one state, not every copy. A version never reserved is ignored.
    fn release(&mut self, version: i64);
}

/// A budget that always has room.
#[derive(Debug, Clone, Copy, Default)]
pub struct Unbounded;

impl StateBudget for Unbounded {
    fn reserve(&mut self, _state: &ClusterState) -> Result<(), String> {
        Ok(())
    }

    fn release(&mut self, _version: i64) {}
}

/// What the host takes back from a leader that stepped down.
pub struct Handback<P, S> {
    /// The coordination state.
    pub coordination: CoordinationState<P, S>,
    /// This node's last vote.
    pub last_join: Option<Join>,
    /// The highest term seen.
    pub max_term_seen: i64,
}
