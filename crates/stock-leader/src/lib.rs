//! The work of an elected stock cluster manager, ported from 3.10.0's
//! `org.opensearch.cluster.service` and the leader half of
//! `org.opensearch.cluster.coordination`, for a Rust node that stays the
//! manager of a stock cluster with no Java cluster-manager-eligible node
//! (ADR 0227).
//!
//! Sans-IO. [`TaskQueue`] holds cluster-state update tasks by priority and
//! batching key; [`ManagerService`] runs one batch at a time over the
//! current state and hands the state it made to publication.
//!
//! [`Publication`] runs one publication round: the state or a diff to
//! each node, the commit on a publish quorum, the end once every node
//! applied it or dropped out.
//!
//! [`Bodies`] writes what a round sends, each form once.
//!
//! [`execute_joins`] adds joining nodes to the state after the built-in
//! join validators ([`validate_join`]).
//!
//! [`JoinIntake`] takes join requests as they arrive: validated by the
//! joining node and submitted while leading, held while a candidate,
//! refused while following; [`ValidationBody`] is the state it validates.
//!
//! [`FollowersChecker`] checks every other node of the cluster and
//! reports the ones that fail.
//!
//! [`LagDetector`] reports the nodes that have not applied a published
//! state a time-out after its publication completed.
//!
//! [`improve_configuration`] moves the voting configuration as eligible
//! nodes join and leave ([`reconfigure()`]).
//!
//! [`Leader`] runs all of these as the elected manager: joins into
//! tasks, batches into publications, the role handed on to a Java node
//! or the configuration moved.
//!
//! Not built yet: cluster bootstrap.

pub mod followers;
pub mod joins;
pub mod lag;
pub mod leader;
pub mod publication;
pub mod reconfigure;
pub mod service;
pub mod tasks;

pub use followers::{CheckAnswer, CheckId, CheckStep, FollowersChecker};
pub use joins::{
    ELECT_LEADER, JOIN_EXISTING_LEADER, JoinIntake, JoinRefusal, JoinStep, JoinTask, Role, Votes,
    execute_joins, validate_join,
};
pub use lag::{LagDetector, Lagging};
pub use leader::{
    AdminOp, AdminTimeouts, Allocator, Effect as LeaderEffect, FailedCopy, Handback, Leader,
    LeaderSettings, LeaderTask, Limits, MAX_QUEUED_SOURCE_BYTES, MAX_SOURCE_BYTES, MappingFailure,
    MappingTask, NODE_LEFT_SOURCE, POST_JOIN_REROUTE, REROUTE_SOURCE, SHARD_FAILED_SOURCE,
    STARTED_REROUTE, ShardCopy, StateBudget, TaskKey, Unbounded,
};
pub use publication::{
    Bodies, Coordination, Effect, Finished, Form, Publication, SendFailure, TargetState,
    ValidationBody,
};
pub use reconfigure::{improve_configuration, reconfigure};
pub use service::{
    BatchResult, ManagerService, NextState, Outcome, Published, Step, TaskExecutors, TaskFailure,
};
pub use tasks::{Batch, PendingTask, Priority, Queued, SubmitError, TaskId, TaskQueue};
