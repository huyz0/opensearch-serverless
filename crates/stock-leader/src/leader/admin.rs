//! The metadata services' tasks (`AckedClusterStateUpdateTask`s of
//! `MetadataDeleteIndexService` and the like): each its own batch, as the
//! Java submits them with an executor of their own, run by
//! `oss-stock-metadata`'s executor, then a reroute, as the Java's last line
//! does; answered once every node acked its state
//! ([`super::acks`], the metadata tasks' own book).

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::customs::common::Index;
use oss_stock_manager::{ElectionStrategy, PersistedState};
use oss_stock_metadata::{MAX_TOMBSTONES, delete_indices};

use super::routing::{self, Allocator};
use super::{Effect, Leader, LeaderTask, Life, TaskKey};
use crate::service::{BatchResult, TaskFailure};
use crate::tasks::Priority;

/// A metadata change a client asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum AdminOp {
    /// `indices:admin/delete`, its indices resolved by the host.
    Delete {
        /// The indices, in the order the host resolved them.
        indices: Vec<Index>,
        /// The wall clock when the request came, in epoch milliseconds:
        /// the tombstones' date.
        wall_ms: i64,
        /// `cluster.indices.tombstones.size`, a node setting ([`MAX_TOMBSTONES`]
        /// by default).
        max_tombstones: usize,
    },
}

impl AdminOp {
    /// A delete dated `wall_ms` with the default graveyard cap.
    pub fn delete(indices: Vec<Index>, wall_ms: i64) -> Self {
        Self::Delete {
            indices,
            wall_ms,
            max_tombstones: MAX_TOMBSTONES,
        }
    }

    /// The task's source, as the Java's (`delete-index [[name/uuid], ...]`).
    fn source(&self) -> String {
        match self {
            // ALLOC: the source, once per task.
            Self::Delete { indices, .. } => format!("delete-index {}", index_list(indices)),
        }
    }
}

/// `indices` as Java prints an array or set of them: `[[a/u], [b/u]]`.
fn index_list(indices: &[Index]) -> String {
    // ALLOC: one name per index, once per task.
    let names: Vec<String> = indices.iter().map(index_text).collect();
    // ALLOC: the list, once per task.
    format!("[{}]", names.join(", "))
}

/// `Index.toString`.
fn index_text(index: &Index) -> String {
    if index.uuid == "_na_" {
        // ALLOC: one name per index of a task's source.
        return format!("[{}]", index.name);
    }
    // ALLOC: one name per index of a task's source.
    format!("[{}/{}]", index.name, index.uuid)
}

/// How long a metadata task may wait, from the request's own time-outs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdminTimeouts {
    /// `cluster_manager_timeout`: how long it may wait in the queue
    /// (`None`: no bound).
    pub queue_ms: Option<u64>,
    /// `timeout`: how long its acks are waited for, from the start of the
    /// publication of its state. Java answers a negative time-out `false`
    /// at the commit, as it does zero: the host maps it to zero.
    pub ack_ms: u64,
}

/// Runs one metadata task over `state`, then reroutes what it changed.
pub(super) fn execute(
    state: &ClusterState,
    op: &AdminOp,
    allocator: &mut dyn Allocator,
    now_ms: u64,
) -> BatchResult {
    let (changed, reason) = match op {
        AdminOp::Delete {
            indices,
            wall_ms,
            max_tombstones,
        } => match delete_indices(state, indices, *wall_ms, *max_tombstones) {
            // ALLOC: the reroute's reason, once per task.
            Ok(next) => (next, format!("deleted indices [{}]", index_list(indices))),
            Err(failure) => {
                return routing::failed(1, &TaskFailure::Metadata(Box::new(failure)));
            }
        },
    };
    match allocator.reroute(&changed, &reason, now_ms) {
        Ok(rerouted) => routing::succeeded(1, state, Some(rerouted.unwrap_or(changed))),
        Err(failure) => routing::failed(1, &failure),
    }
}

impl<P: PersistedState, S: ElectionStrategy, C> Leader<P, S, C> {
    /// Queues a metadata task (`URGENT`, its own batch), answered on
    /// `call` with [`Effect::AdminAnswer`]: acknowledged or not once its
    /// state is applied, or why it failed. Not leading, it fails
    /// `NotClusterManager`; past the queue's bound, `Throttled`.
    pub fn admin(&mut self, call: C, op: AdminOp, timeouts: AdminTimeouts, now_ms: u64) {
        let refused = if self.life != Life::Leading {
            Some(TaskFailure::NotClusterManager)
        } else if !self.service.has_room(1) || self.acks.len() >= self.limits.queued_tasks {
            // ALLOC: one message per refused task.
            Some(TaskFailure::Throttled(format!(
                "the cluster-manager task queue holds at most [{}] tasks",
                self.limits.queued_tasks
            )))
        } else {
            None
        };
        if let Some(failure) = refused {
            self.effects.push_back(Effect::AdminAnswer {
                call,
                result: Err(failure),
            });
            return;
        }
        let source = op.source();
        self.unbatched = self.unbatched.wrapping_add(1);
        let ack = self.acks.admin.add(call, timeouts.ack_ms, 0);
        let task = LeaderTask::Admin {
            ack,
            // ALLOC: the request, one per task.
            op: Box::new(op),
        };
        let submitted = self.service.submit(
            TaskKey::Unbatched(self.unbatched),
            Priority::Urgent,
            &source,
            // ALLOC: the one task of its batch.
            vec![task],
            now_ms,
            timeouts.queue_ms,
        );
        // Room was checked; a refusal still answers the call.
        if let Err(refused) = submitted {
            // ALLOC: one message for a refused task.
            let message = format!("the cluster-manager task queue refused the task: {refused}");
            let failure = TaskFailure::Throttled(message);
            self.acks.admin.fail(ack, failure, &mut self.effects);
            return;
        }
        self.drive(now_ms);
    }

    /// A metadata task's outcome: a failure before its state committed
    /// answers now; a success is answered by its acks, or at once when its
    /// state did not change.
    pub(super) fn admin_answered(&mut self, ack: u64, result: Result<(), TaskFailure>) {
        match result {
            Ok(()) => self.acks.admin.succeeded(ack, &mut self.effects),
            Err(failure) => self.acks.admin.fail(ack, failure, &mut self.effects),
        }
    }
}

#[cfg(test)]
#[path = "admin_tests.rs"]
mod tests;
