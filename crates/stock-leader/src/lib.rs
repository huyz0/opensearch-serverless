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
//! Not built yet: joins, the followers checker,
//! the lag detector, the reconfigurator, cluster bootstrap.

pub mod publication;
pub mod service;
pub mod tasks;

pub use publication::{
    Bodies, Coordination, Effect, Finished, Form, Publication, SendFailure, TargetState,
};
pub use service::{
    BatchResult, ManagerService, NextState, Outcome, Published, Step, TaskExecutors, TaskFailure,
};
pub use tasks::{Batch, PendingTask, Priority, Queued, SubmitError, TaskId, TaskQueue};
