//! The leader's task executors: joins (`JoinTaskExecutor`) and the
//! reconfiguration task.

use oss_stock_cluster_state::ClusterState;
use oss_stock_manager::{CoordinationState, ElectionStrategy, PersistedState};
use oss_transport::node::DiscoveryNode;

use super::{LeaderTask, TaskKey};
use crate::joins::{JoinTask, execute_joins};
use crate::reconfigure::improve_configuration;
use crate::service::{BatchResult, NextState, TaskExecutors};
use crate::tasks::Queued;

/// The executors over the leader's coordination state.
pub(super) struct Executors<'a, P, S> {
    pub(super) local: &'a DiscoveryNode,
    pub(super) coordination: &'a CoordinationState<P, S>,
    pub(super) auto_shrink: bool,
}

impl<P: PersistedState, S: ElectionStrategy, C> TaskExecutors<TaskKey, LeaderTask<C>>
    for Executors<'_, P, S>
{
    fn execute(
        &mut self,
        key: &TaskKey,
        state: &ClusterState,
        tasks: &[Queued<LeaderTask<C>>],
    ) -> BatchResult {
        match key {
            TaskKey::Join => {
                // ALLOC: one join task per task of the batch.
                let joins: Vec<Queued<JoinTask>> = tasks
                    .iter()
                    .filter_map(|queued| match &queued.task {
                        LeaderTask::Join { task, .. } => Some(Queued {
                            id: queued.id,
                            source: queued.source.clone(),
                            priority: queued.priority,
                            submitted_ms: queued.submitted_ms,
                            timeout_ms: queued.timeout_ms,
                            task: JoinTask::clone(task),
                        }),
                        LeaderTask::Reconfigure => None,
                    })
                    .collect();
                debug_assert_eq!(joins.len(), tasks.len(), "one key, one kind of task");
                execute_joins(state, &self.local.id, &joins)
            }
            TaskKey::Reconfigure => {
                let next = improve_configuration(
                    state,
                    self.local,
                    |node| self.coordination.contains_join_vote_for(node),
                    self.auto_shrink,
                );
                BatchResult {
                    state: next.map(|state| NextState {
                        state,
                        routing_changed: false,
                        metadata_changed: true,
                    }),
                    // ALLOC: one outcome per task of the batch.
                    outcomes: tasks.iter().map(|_| Ok(())).collect(),
                }
            }
        }
    }
}
