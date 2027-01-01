//! Shard state in the leader's tasks: copies that started or failed on
//! their data nodes (`ShardStateAction` with its
//! `ShardStartedClusterStateTaskExecutor` and
//! `ShardFailedClusterStateTaskExecutor`), and the reroute each asks for
//! once its state is published (`clusterStatePublished`).
//!
//! The allocation is the host's ([`super::Allocator`]); this module finds
//! the copies a request names, drops the stale requests as the Java does
//! and hands the rest to the host in one round per batch.

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_stock_cluster_state::routing::Index;
use oss_stock_cluster_state::routing::shard::state;
use oss_stock_manager::{ElectionStrategy, PersistedState};
use oss_stock_wire::cluster_shard::{FailedShardEntry, StartedShardEntry};
use oss_stock_wire::exception::WireException;
use oss_stock_wire::shard::{Index as WireIndex, ShardId};

use super::routing::{self, Allocator};
use super::{Effect, Leader, LeaderTask, Life, TaskKey};
use crate::service::{BatchResult, TaskFailure};
use crate::tasks::Priority;

/// The source of a shard-failed task.
pub const SHARD_FAILED_SOURCE: &str = "shard-failed";

/// The reason of the reroute a published shard-started batch asks for.
pub const STARTED_REROUTE: &str = "reroute after starting shards";

/// The Java's exception for a request whose primary term is not the
/// shard's.
const NO_LONGER_PRIMARY: &str = "NoLongerPrimaryShardException";

/// A copy of the routing table, named by its allocation id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardCopy {
    /// Its index, as the routing table (or, for a stale copy, the
    /// metadata) names it.
    pub index: Index,
    /// The shard number.
    pub shard: i32,
    /// The copy's allocation id.
    pub allocation_id: String,
}

/// A copy to fail (`FailedShard`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedCopy {
    /// The copy.
    pub copy: ShardCopy,
    /// Why, in words.
    pub message: String,
    /// The failure the request carried. Allocation keeps it as the bytes
    /// from the presence flag on: the flag, then `raw` (or the exception
    /// written again when `raw` is empty, as for one made here).
    pub failure: Option<WireException>,
    /// Whether its id leaves the in-sync set.
    pub mark_as_stale: bool,
    /// The node the routing table holds the copy on.
    pub node: String,
}

/// A copy a request named (`RoutingTable.getByAllocationId`).
struct Matched {
    copy: ShardCopy,
    primary: bool,
    initializing: bool,
    node: String,
}

/// `getByAllocationId`: the copy with allocation id `id` among the
/// shard's copies on a node and the targets of those relocating. The
/// index is found by name alone, as the Java's lookup does.
///
/// A started primary whose index uuid has no metadata starts with no term
/// check, where the Java's assertion (or a null dereference) fails the
/// batch; allocation ids are random, so no live request names such a
/// copy.
fn by_allocation_id(state: &ClusterState, shard: &ShardId, id: &str) -> Option<Matched> {
    let table = state.routing_table.indices.get(&shard.index.name)?;
    let copies = table.shards.get(&shard.id)?;
    copies.shards.iter().find_map(|routing| {
        let allocation = routing.allocation_id.as_ref()?;
        let copy = |node: &String, initializing| Matched {
            copy: ShardCopy {
                index: table.index.clone(),
                shard: shard.id,
                allocation_id: id.to_owned(),
            },
            primary: routing.primary,
            initializing,
            node: node.clone(),
        };
        let target = routing
            .relocating_node_id
            .as_ref()
            .filter(|_| routing.state == state::RELOCATING)
            .filter(|_| allocation.relocation_id.as_deref() == Some(id));
        if let Some(node) = target {
            return Some(copy(node, true));
        }
        routing
            .current_node_id
            .as_ref()
            .filter(|_| allocation.id == id)
            .map(|node| copy(node, routing.state == state::INITIALIZING))
    })
}

/// `Metadata.index(Index)`: the index of that name, when its uuid is the
/// one named.
fn index_metadata<'s>(state: &'s ClusterState, index: &WireIndex) -> Option<&'s IndexMetadata> {
    state
        .metadata
        .indices
        .get(&index.name)
        .map(|m| &**m)
        .filter(|m| m.settings.get("index.uuid").unwrap_or("_na_") == index.uuid)
}

/// `IndexMetadata.primaryTerm(shard)`.
fn primary_term(metadata: &IndexMetadata, shard: i32) -> i64 {
    metadata
        .primary_terms
        .get(&shard)
        .copied()
        .unwrap_or_default()
}

/// A batch's outcome: every task succeeds but those the round took,
/// which fail with it when it fails.
fn finish(
    mut outcomes: Vec<Result<(), TaskFailure>>,
    applied: &[usize],
    state: &ClusterState,
    round: Option<Result<Option<ClusterState>, TaskFailure>>,
) -> BatchResult {
    let next = match round {
        Some(Ok(next)) => next,
        Some(Err(failure)) => {
            for &i in applied {
                outcomes[i] = Err(failure.clone());
            }
            None
        }
        None => None,
    };
    BatchResult {
        state: routing::next_state(state, next),
        outcomes,
    }
}

/// `ShardStartedClusterStateTaskExecutor.execute`: the initializing
/// copies the requests name start in one round. A request for a copy the
/// table no longer holds, one no longer initializing, or a primary's of
/// an earlier primary term is stale and succeeds without a change.
pub(super) fn start_shards<'e>(
    state: &ClusterState,
    entries: impl Iterator<Item = &'e StartedShardEntry>,
    tasks: usize,
    allocator: &mut dyn Allocator,
    now_ms: u64,
) -> BatchResult {
    // ALLOC: one outcome per task of the batch.
    let outcomes = vec![Ok(()); tasks];
    let mut applied = Vec::new();
    let mut started: Vec<ShardCopy> = Vec::new();
    for (i, entry) in entries.enumerate() {
        let Some(matched) = by_allocation_id(state, &entry.shard, &entry.allocation_id) else {
            continue;
        };
        let earlier_term = matched.primary
            && entry.primary_term > 0
            && index_metadata(state, &entry.shard.index)
                .is_some_and(|m| primary_term(m, entry.shard.id) != entry.primary_term);
        if earlier_term || !matched.initializing {
            continue;
        }
        // ALLOC: one index per task of the batch.
        applied.push(i);
        if !started.contains(&matched.copy) {
            // ALLOC: one copy per task of the batch.
            started.push(matched.copy);
        }
    }
    let round =
        (!started.is_empty()).then(|| allocator.apply_started_shards(state, &started, now_ms));
    finish(outcomes, &applied, state, round)
}

/// `ShardFailedClusterStateTaskExecutor.execute`: the copies the requests
/// name fail in one round, and the in-sync ids of those a write did not
/// reach (a primary term above zero) that the table no longer holds go
/// stale. A request of an earlier primary term fails
/// `NoLongerPrimaryShardException`; one for an unknown index or a copy
/// gone for good succeeds without a change.
pub(super) fn fail_shards<'e>(
    state: &ClusterState,
    entries: impl Iterator<Item = &'e FailedShardEntry>,
    tasks: usize,
    allocator: &mut dyn Allocator,
    now_ms: u64,
) -> BatchResult {
    // ALLOC: one outcome per task of the batch.
    let mut outcomes = vec![Ok(()); tasks];
    let mut applied = Vec::new();
    let mut failed: Vec<FailedCopy> = Vec::new();
    let mut stale: Vec<ShardCopy> = Vec::new();
    for (i, entry) in entries.enumerate() {
        let Some(metadata) = index_metadata(state, &entry.shard.index) else {
            continue;
        };
        let current = primary_term(metadata, entry.shard.id);
        if entry.primary_term > 0 && current != entry.primary_term {
            outcomes[i] = Err(TaskFailure::Exception {
                exception: NO_LONGER_PRIMARY,
                // ALLOC: one message per task of the batch.
                message: format!(
                    "primary term [{}] did not match current primary term [{current}]",
                    entry.primary_term
                ),
            });
            continue;
        }
        match by_allocation_id(state, &entry.shard, &entry.allocation_id) {
            Some(matched) => {
                // ALLOC: one copy per task of the batch.
                failed.push(FailedCopy {
                    copy: matched.copy,
                    message: entry.message.clone(),
                    failure: entry.failure.clone(),
                    mark_as_stale: entry.mark_as_stale,
                    node: matched.node,
                });
            }
            None if entry.primary_term > 0
                && metadata
                    .in_sync_allocation_ids
                    .get(&entry.shard.id)
                    .is_some_and(|ids| ids.contains(&entry.allocation_id)) =>
            {
                // ALLOC: one copy per task of the batch.
                stale.push(ShardCopy {
                    index: Index {
                        name: entry.shard.index.name.clone(),
                        uuid: entry.shard.index.uuid.clone(),
                    },
                    shard: entry.shard.id,
                    allocation_id: entry.allocation_id.clone(),
                });
            }
            None => continue,
        }
        // ALLOC: one index per task of the batch.
        applied.push(i);
    }
    let round = (!failed.is_empty() || !stale.is_empty())
        .then(|| allocator.apply_failed_shards(state, &failed, &stale, now_ms));
    finish(outcomes, &applied, state, round)
}

/// The copies of `state` on no node (`RoutingNodes.unassigned().size()`).
fn unassigned(state: &ClusterState) -> usize {
    state
        .routing_table
        .indices
        .iter()
        .flat_map(|(_, index)| index.shards.iter())
        .flat_map(|(_, shard)| &shard.shards)
        .filter(|copy| copy.state == state::UNASSIGNED)
        .count()
}

impl<P: PersistedState, S: ElectionStrategy, C> Leader<P, S, C> {
    /// `ShardStartedTransportHandler`: queues the started copy
    /// (`URGENT`). The host answers the request at once, empty, as the
    /// Java does. Not leading, or past the queue's bound, the request is
    /// dropped (past the bound with an [`Effect::TaskFailed`] naming it):
    /// the data node sends it again with each state that still shows the
    /// copy initializing.
    pub fn shard_started(&mut self, entry: StartedShardEntry, now_ms: u64) {
        if self.life != Life::Leading {
            return;
        }
        // ALLOC: the task's source, as the Java's `shard-started <entry>`.
        let source = format!(
            "shard-started StartedShardEntry{{shardId [[{}][{}]], allocationId [{}], primary term [{}], message [{}]}}",
            entry.shard.index.name,
            entry.shard.id,
            entry.allocation_id,
            entry.primary_term,
            entry.message
        );
        if !self.service.has_room(1) {
            let failure = TaskFailure::Refused(format!(
                "the cluster-manager task queue holds at most [{}] tasks",
                self.limits.queued_tasks
            ));
            self.effects
                .push_back(Effect::TaskFailed { source, failure });
            return;
        }
        let task = LeaderTask::ShardStarted {
            // ALLOC: the request, one per task.
            entry: Box::new(entry),
        };
        let submitted = self.service.submit(
            TaskKey::ShardStarted,
            Priority::Urgent,
            &source,
            vec![task],
            now_ms,
            None,
        );
        debug_assert!(submitted.is_ok(), "room was checked");
        self.drive(now_ms);
    }

    /// `ShardFailedTransportHandler`: queues the failed copy (`HIGH`),
    /// answered on `call` with [`Effect::ShardFailedAnswer`] once its
    /// state is applied. Not leading, it fails `NotClusterManager`; past
    /// the queue's bound, `FailedToCommit`: the data node tries again
    /// with the next state either way.
    pub fn shard_failed(&mut self, entry: FailedShardEntry, call: C, now_ms: u64) {
        let refused = if self.life != Life::Leading {
            Some(TaskFailure::NotClusterManager)
        } else if !self.service.has_room(1) {
            Some(TaskFailure::FailedToCommit(format!(
                "the cluster-manager task queue holds at most [{}] tasks",
                self.limits.queued_tasks
            )))
        } else {
            None
        };
        if let Some(failure) = refused {
            self.effects.push_back(Effect::ShardFailedAnswer {
                call,
                result: Err(failure),
            });
            return;
        }
        let task = LeaderTask::ShardFailed {
            call,
            // ALLOC: the request, one per task.
            entry: Box::new(entry),
        };
        let submitted = self.service.submit(
            TaskKey::ShardFailed,
            Priority::High,
            SHARD_FAILED_SOURCE,
            vec![task],
            now_ms,
            None,
        );
        debug_assert!(submitted.is_ok(), "room was checked");
        self.drive(now_ms);
    }

    /// `clusterStatePublished` of the executor whose batch the applied
    /// state carried: a reroute after starting shards, or after failing
    /// some while copies are left unassigned.
    pub(super) fn after_published(&mut self, key: TaskKey, now_ms: u64) {
        let priority = self.settings.shard_state_reroute_priority;
        match key {
            TaskKey::ShardStarted => self.request_reroute(STARTED_REROUTE, priority, now_ms),
            TaskKey::ShardFailed => {
                let left = unassigned(&self.applied);
                if left > 0 {
                    // ALLOC: the reroute's reason, once per published batch.
                    let reason = format!("[{left}] unassigned shards after failing shards");
                    self.request_reroute(&reason, priority, now_ms);
                }
            }
            TaskKey::Join
            | TaskKey::Reconfigure
            | TaskKey::NodeLeft
            | TaskKey::Reroute
            | TaskKey::PutMapping
            | TaskKey::Unbatched(_) => {}
        }
    }
}
