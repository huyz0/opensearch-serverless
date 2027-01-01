//! The leader's task executors: joins (`JoinTaskExecutor`), the
//! reconfiguration task, node removal, the batched reroute and the
//! shard-started and shard-failed tasks, mapping updates and the
//! metadata tasks.

use oss_stock_cluster_state::ClusterState;
use oss_stock_manager::{CoordinationState, ElectionStrategy, PersistedState};
use oss_transport::node::DiscoveryNode;

use super::mapping::{self, MappingOut};
use super::routing::{self, Allocator, Reroutes};
use super::{LeaderTask, TaskKey};
use super::{admin, shards};
use crate::joins::{JoinTask, execute_joins};
use crate::reconfigure::improve_configuration;
use crate::service::{BatchResult, NextState, TaskExecutors, TaskFailure};
use crate::tasks::Queued;

/// The executors over the leader's coordination state.
pub(super) struct Executors<'a, P, S> {
    pub(super) local: &'a DiscoveryNode,
    pub(super) coordination: &'a CoordinationState<P, S>,
    pub(super) auto_shrink: bool,
    pub(super) allocator: &'a mut dyn Allocator,
    pub(super) reroutes: &'a mut Reroutes,
    pub(super) now_ms: u64,
    /// Set when a join batch added a node: a post-join reroute is due.
    pub(super) post_join_reroute: bool,
    /// What a mapping batch left beside its outcomes.
    pub(super) mapping: MappingOut,
    /// The ack id of the metadata task a batch ran.
    pub(super) admin: Option<u64>,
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
                        _ => None,
                    })
                    .collect();
                debug_assert_eq!(joins.len(), tasks.len(), "one key, one kind of task");
                self.joins(state, &joins)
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
            TaskKey::NodeLeft => routing::remove_nodes(
                state,
                tasks.iter().filter_map(|queued| match &queued.task {
                    LeaderTask::NodeLeft { node, reason } => Some((&**node, reason.as_str())),
                    _ => None,
                }),
                tasks.len(),
                self.allocator,
                self.now_ms,
            ),
            TaskKey::Reroute => {
                // A promoted request's task does nothing; the pending one
                // reroutes once for the batch.
                let current = tasks.iter().find_map(|queued| match &queued.task {
                    LeaderTask::Reroute { generation, reason }
                        if self.reroutes.take(*generation) =>
                    {
                        Some(reason.as_str())
                    }
                    _ => None,
                });
                let Some(reason) = current else {
                    return routing::succeeded(tasks.len(), state, None);
                };
                match self.allocator.reroute(state, reason, self.now_ms) {
                    Ok(next) => routing::succeeded(tasks.len(), state, next),
                    Err(failure) => routing::failed(tasks.len(), &failure),
                }
            }
            TaskKey::ShardStarted => shards::start_shards(
                state,
                tasks.iter().filter_map(|queued| match &queued.task {
                    LeaderTask::ShardStarted { entry } => Some(&**entry),
                    _ => None,
                }),
                tasks.len(),
                self.allocator,
                self.now_ms,
            ),
            TaskKey::PutMapping => mapping::put_mappings(
                state,
                tasks.iter().filter_map(|queued| match &queued.task {
                    LeaderTask::PutMapping { ack, task } => Some((*ack, &**task)),
                    _ => None,
                }),
                tasks.len(),
                &mut self.mapping,
            ),
            TaskKey::Unbatched(_) => match tasks.first().map(|queued| &queued.task) {
                Some(LeaderTask::Admin { ack, op }) => {
                    self.admin = Some(*ack);
                    admin::execute(state, op, self.allocator, self.now_ms)
                }
                _ => routing::failed(
                    tasks.len(),
                    &TaskFailure::Refused("an unbatched task is a metadata task".to_owned()),
                ),
            },
            TaskKey::ShardFailed => shards::fail_shards(
                state,
                tasks.iter().filter_map(|queued| match &queued.task {
                    LeaderTask::ShardFailed { entry, .. } => Some(&**entry),
                    _ => None,
                }),
                tasks.len(),
                self.allocator,
                self.now_ms,
            ),
        }
    }
}

impl<P, S> Executors<'_, P, S> {
    /// `JoinTaskExecutor.execute`: a batch that added or replaced a node
    /// (`nodesChanged`) asks for a post-join reroute, then adapts the
    /// auto-expanded replica counts in its own state.
    fn joins(&mut self, state: &ClusterState, joins: &[Queued<JoinTask>]) -> BatchResult {
        let mut result = execute_joins(state, &self.local.id, joins);
        let Some(next) = result
            .state
            .as_mut()
            .filter(|next| next.state.nodes.nodes != state.nodes.nodes)
        else {
            return result;
        };
        self.post_join_reroute = true;
        match self
            .allocator
            .adapt_auto_expand_replicas(&next.state, self.now_ms)
        {
            Ok(Some(adapted)) => {
                next.routing_changed |= adapted.routing_table != next.state.routing_table;
                next.metadata_changed |= adapted.metadata != next.state.metadata;
                next.state = adapted;
                result
            }
            Ok(None) => result,
            Err(failure) => routing::failed(joins.len(), &failure),
        }
    }
}
