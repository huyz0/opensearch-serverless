//! Shard allocation in the leader's tasks: replica counts adapted in a
//! join's own state (`JoinTaskExecutor` with
//! `AllocationService.adaptAutoExpandReplicas`), the batched reroute
//! (`BatchedRerouteService`) and node removal
//! (`NodeRemovalClusterStateTaskExecutor`).
//!
//! The allocation itself is the host's ([`Allocator`]): it owns
//! `oss-stock-allocation`'s service, its gateway fetches and the times it
//! keeps between rounds.

use oss_stock_cluster_state::ClusterState;
use oss_stock_coordination::wire::node_text;
use oss_transport::node::DiscoveryNode;

use oss_stock_manager::{ElectionStrategy, PersistedState};

use super::shards::{FailedCopy, ShardCopy};
use super::{Leader, LeaderTask, Life, TaskKey};
use crate::service::{BatchResult, NextState, TaskFailure};
use crate::tasks::Priority;

/// The source of a reroute task (`BatchedRerouteService`'s
/// `CLUSTER_UPDATE_TASK_SOURCE`), followed by its reason in brackets.
pub const REROUTE_SOURCE: &str = "cluster_reroute";

/// The reason of the reroute a join that added a node asks for.
pub const POST_JOIN_REROUTE: &str = "post-join reroute";

/// The source of a node removal task.
pub const NODE_LEFT_SOURCE: &str = "node-left";

/// Shard allocation as the leader's tasks use it, over the host's
/// `AllocationService`. Each call runs inside a task batch, on the state
/// the batch builds, at `now_ms` (the host's clock for the round, also
/// the time its delay bookkeeping counts from); `None` means nothing
/// changed. The host sends the gateway fetches a round makes itself, and
/// asks for another reroute ([`super::Leader::reroute`]) when their
/// answers come back or a round asks for one. A round's state may still
/// fail to publish; the delays it kept are the host's to keep or drop
/// with the next applied state.
pub trait Allocator {
    /// `adaptAutoExpandReplicas`: every auto-expanded replica count set to
    /// what the nodes call for.
    ///
    /// # Errors
    ///
    /// The exception the round threw, which fails the batch.
    fn adapt_auto_expand_replicas(
        &mut self,
        state: &ClusterState,
        now_ms: u64,
    ) -> Result<Option<ClusterState>, TaskFailure>;

    /// `disassociateDeadNodes(state, true, reason)`: the copies on nodes
    /// no longer in the state fail as `NODE_LEFT`, then a reroute.
    ///
    /// # Errors
    ///
    /// The exception the round threw, which fails the batch.
    fn disassociate_dead_nodes(
        &mut self,
        state: &ClusterState,
        reason: &str,
        now_ms: u64,
    ) -> Result<Option<ClusterState>, TaskFailure>;

    /// `reroute(state, reason)`.
    ///
    /// # Errors
    ///
    /// The exception the round threw, which fails the batch.
    fn reroute(
        &mut self,
        state: &ClusterState,
        reason: &str,
        now_ms: u64,
    ) -> Result<Option<ClusterState>, TaskFailure>;

    /// `applyStartedShards`: each copy, initializing in `state` and named
    /// once, starts.
    ///
    /// # Errors
    ///
    /// The exception the round threw, which fails the batch's tasks that
    /// named a copy.
    fn apply_started_shards(
        &mut self,
        state: &ClusterState,
        started: &[ShardCopy],
        now_ms: u64,
    ) -> Result<Option<ClusterState>, TaskFailure>;

    /// `applyFailedShards`: the `stale` ids leave their in-sync sets, the
    /// `failed` copies fail, then a reroute.
    ///
    /// # Errors
    ///
    /// The exception the round threw, which fails the batch's tasks that
    /// named a copy.
    fn apply_failed_shards(
        &mut self,
        state: &ClusterState,
        failed: &[FailedCopy],
        stale: &[ShardCopy],
        now_ms: u64,
    ) -> Result<Option<ClusterState>, TaskFailure>;
}

/// `BatchedRerouteService`'s one pending reroute: a request while one is
/// pending at the same or a more urgent priority joins it; a more urgent
/// request submits another task, and the pending one, when it runs, does
/// nothing.
#[derive(Debug, Default)]
pub(super) struct Reroutes {
    pending: Option<(Priority, u64)>,
    next: u64,
}

impl Reroutes {
    /// Whether the pending reroute covers a request at `priority`: it
    /// is pending at the same or a more urgent priority.
    pub(super) fn covers(&self, priority: Priority) -> bool {
        self.pending.is_some_and(|(pending, _)| priority >= pending)
    }

    /// A reroute task at `priority` is submitted: its generation, now
    /// the pending one.
    pub(super) fn start(&mut self, priority: Priority) -> u64 {
        self.next = self.next.wrapping_add(1);
        self.pending = Some((priority, self.next));
        self.next
    }

    /// Whether the task of `generation` is the pending one, which it no
    /// longer is once it runs.
    pub(super) fn take(&mut self, generation: u64) -> bool {
        let current = self.pending.is_some_and(|(_, g)| g == generation);
        if current {
            self.pending = None;
        }
        current
    }
}

/// A batch whose allocation round failed: every task fails with the
/// round's exception, as the Java's `onFailure` for a batch that threw.
pub(super) fn failed(tasks: usize, failure: &TaskFailure) -> BatchResult {
    BatchResult {
        state: None,
        // ALLOC: one outcome per task of the batch.
        outcomes: (0..tasks).map(|_| Err(failure.clone())).collect(),
    }
}

/// A batch whose tasks all succeed, with the state they made from
/// `state`; the routing table and metadata count as changed only when
/// they differ, as the Java's version patching tells by identity.
pub(super) fn succeeded(
    tasks: usize,
    state: &ClusterState,
    next: Option<ClusterState>,
) -> BatchResult {
    BatchResult {
        state: next_state(state, next),
        // ALLOC: one outcome per task of the batch.
        outcomes: (0..tasks).map(|_| Ok(())).collect(),
    }
}

/// The state a round made from `state`, its routing table and metadata
/// counted as changed only when they differ.
pub(super) fn next_state(state: &ClusterState, next: Option<ClusterState>) -> Option<NextState> {
    next.map(|next| NextState {
        routing_changed: next.routing_table != state.routing_table,
        metadata_changed: next.metadata != state.metadata,
        state: next,
    })
}

/// `NodeRemovalClusterStateTaskExecutor.execute`: the nodes still in the
/// state, as the same process (`nodeExists` compares ephemeral ids), leave
/// it, then their copies through `disassociateDeadNodes`, whose reason
/// describes every task (`describeTasks`). No node to remove, nothing
/// changes.
pub(super) fn remove_nodes<'n>(
    state: &ClusterState,
    nodes: impl Iterator<Item = (&'n DiscoveryNode, &'n str)>,
    tasks: usize,
    allocator: &mut dyn Allocator,
    now_ms: u64,
) -> BatchResult {
    let mut next = None::<ClusterState>;
    // ALLOC: one description per task of the batch.
    let mut described: Vec<String> = Vec::with_capacity(tasks);
    for (node, reason) in nodes {
        // ALLOC: one description per task of the batch.
        described.push(format!("{} reason: {reason}", node_text(node)));
        let present = state
            .nodes
            .nodes
            .get(&node.id)
            .is_some_and(|n| n.ephemeral_id == node.ephemeral_id);
        if present {
            // ALLOC: one copy of the state for the batch.
            let next = next.get_or_insert_with(|| state.clone());
            next.nodes.nodes.remove(&node.id);
        }
    }
    let Some(remaining) = next else {
        return succeeded(tasks, state, None);
    };
    // ALLOC: the batch's description, one line per task.
    let reason = described.join(", ");
    match allocator.disassociate_dead_nodes(&remaining, &reason, now_ms) {
        Ok(routed) => succeeded(tasks, state, Some(routed.unwrap_or(remaining))),
        Err(failure) => failed(tasks, &failure),
    }
}

impl<P: PersistedState, S: ElectionStrategy, C> Leader<P, S, C> {
    /// `Coordinator.removeNode`: queues the node's removal
    /// (`node-left`, `IMMEDIATE`). Not leading, nothing happens. The
    /// Java's queue has no bound: past the bound, a removal of a node
    /// still in the state is held and queued once there is room.
    pub fn remove_node(&mut self, node: DiscoveryNode, reason: &str, now_ms: u64) {
        if self.life != Life::Leading {
            return;
        }
        // ALLOC: the removal's reason, kept with its task.
        self.owe_removal(node, reason.to_owned());
        self.drive(now_ms);
    }

    /// `RerouteService.reroute`: a reroute at `priority` unless one at
    /// the same or a more urgent priority is pending. The host asks for
    /// one when its gateway fetches are answered or a round asked for
    /// another.
    pub fn reroute(&mut self, reason: &str, priority: Priority, now_ms: u64) {
        if self.life != Life::Leading {
            return;
        }
        self.request_reroute(reason, priority, now_ms);
        self.drive(now_ms);
    }

    /// Holds a removal for [`Self::submit_owed`], once per process of a
    /// node in the applied state or the one being published (a node
    /// checked from its join's publication can fail before it is
    /// applied); a removal of any other does nothing.
    pub(super) fn owe_removal(&mut self, node: DiscoveryNode, reason: String) {
        let same = |n: &DiscoveryNode| n.ephemeral_id == node.ephemeral_id;
        let present = self.applied.nodes.nodes.get(&node.id).is_some_and(same)
            || self
                .round
                .as_ref()
                .and_then(|r| r.state.nodes.nodes.get(&node.id))
                .is_some_and(same);
        let owed = self
            .owed_removals
            .iter()
            .any(|(n, _)| n.ephemeral_id == node.ephemeral_id);
        if present && !owed {
            // ALLOC: at most one held removal per node of the state.
            self.owed_removals.push_back((node, reason));
        }
    }

    /// Submits the held removals, then the held reroute, while the queue
    /// has room.
    pub(super) fn submit_owed(&mut self, now_ms: u64) {
        while self.service.has_room(1) {
            let Some((node, reason)) = self.owed_removals.pop_front() else {
                break;
            };
            let task = LeaderTask::NodeLeft {
                // ALLOC: the removed node, one per task.
                node: Box::new(node),
                reason,
            };
            let submitted = self.service.submit(
                TaskKey::NodeLeft,
                Priority::Immediate,
                NODE_LEFT_SOURCE,
                vec![task],
                now_ms,
                None,
            );
            debug_assert!(submitted.is_ok(), "room was checked");
        }
        if let Some((priority, reason)) = self.owed_reroute.take() {
            self.request_reroute(&reason, priority, now_ms);
        }
    }

    /// Submits a reroute task unless the pending one covers it. With no
    /// room, the most urgent request is held for [`Self::submit_owed`].
    pub(super) fn request_reroute(&mut self, reason: &str, priority: Priority, now_ms: u64) {
        if self.reroutes.covers(priority) {
            return;
        }
        if !self.service.has_room(1) {
            if self
                .owed_reroute
                .as_ref()
                .is_none_or(|(owed, _)| priority < *owed)
            {
                // ALLOC: the held reroute's reason, one at a time.
                self.owed_reroute = Some((priority, reason.to_owned()));
            }
            return;
        }
        let generation = self.reroutes.start(priority);
        let task = LeaderTask::Reroute {
            generation,
            // ALLOC: the reroute's reason, kept with its task.
            reason: reason.to_owned(),
        };
        // ALLOC: the task's source, `cluster_reroute(<reason>)`.
        let source = format!("{REROUTE_SOURCE}({reason})");
        let submitted = self.service.submit(
            TaskKey::Reroute,
            priority,
            &source,
            vec![task],
            now_ms,
            None,
        );
        debug_assert!(submitted.is_ok(), "room was checked");
    }
}
