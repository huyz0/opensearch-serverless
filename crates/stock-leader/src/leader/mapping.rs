//! Mapping updates in the leader's tasks: the `auto_put` a data node
//! sends for the fields a document added (`TransportAutoPutMappingAction`
//! with `MetadataMappingService.putMapping` and its `PutMappingExecutor`).
//!
//! The merge itself is `oss_stock_mapping::put_mapping`, called once per
//! task over the state the task before it left, each call recovering its
//! index's mapping from that state. Within one batch the Java reuses one
//! mapper per index instead; the bytes agree whenever the batch's tasks
//! all succeed or fail before merging, and a task whose failure comes
//! after its merge (a composite index's validator, a plugin's index
//! creation validator) is refused here before it runs.
//!
//! Refused by name, as a named `OpenSearchException`: an index with a
//! `metadata_write` block (the Java's `ClusterBlockException` carries its
//! blocks, which this leader does not write) and a composite index.
//!
//! Throttled as the Java's `ClusterManagerTaskThrottler` does put-mapping
//! tasks (`ClusterManagerThrottlingException`, which the data node retries
//! after a back-off): past `cluster_manager.throttling.thresholds.put-mapping.value`
//! queued, 10,000 by default and none when negative. A threshold at or
//! past the task queue's own bound never throttles, since the queue
//! refuses first.
//!
//! Bounded beyond the Java: the waits, queued or published, by the task
//! queue's bound, and the queued updates' sources by
//! [`MAX_QUEUED_SOURCE_BYTES`]; past either an update fails to commit,
//! which the data node retries once the state changes. A data node sends
//! at most `indices.mapping.max_in_flight_updates` (10) at once, so a
//! cluster reaches either bound only with a thousand data nodes busy.

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_stock_manager::{ElectionStrategy, PersistedState};
use oss_stock_mapping::Failure;
use oss_stock_wire::common::TimeValue;
use oss_stock_wire::mapping::PutMappingRequest;
use oss_stock_wire::shard::Index;

use super::effects::MappingFailure;
use super::{Effect, Leader, LeaderTask, Life, TaskKey};
use crate::service::{BatchResult, NextState, TaskFailure};
use crate::tasks::Priority;

/// The most bytes of a mapping update, and of a mapping it merges into: a
/// request frame's bound, so no update Java would take is refused for its
/// size.
pub const MAX_SOURCE_BYTES: usize = 16 << 20;

/// The most bytes of the queued mapping updates' sources together: four
/// updates of the largest size.
pub const MAX_QUEUED_SOURCE_BYTES: usize = 4 * MAX_SOURCE_BYTES;

/// `ClusterBlockLevel.METADATA_WRITE`'s ordinal.
const METADATA_WRITE: i32 = 3;

/// The index setting that makes an index composite (`index.composite_index`).
const COMPOSITE_INDEX: &str = "index.composite_index";

/// The cluster setting that throttles put-mapping tasks.
const THROTTLING: &str = "cluster_manager.throttling.thresholds.put-mapping.value";

/// `ClusterManagerTask.PUT_MAPPING`'s threshold.
const DEFAULT_THRESHOLD: i64 = 10_000;

/// What every put-mapping task's source begins with.
const SOURCE_PREFIX: &str = "put-mapping ";

/// The refusal's words, ahead of what is refused.
const REFUSED: &str = "the Rust cluster manager does not merge a mapping";

/// One queued mapping update: its index and source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappingTask {
    /// The concrete index, by name and uuid.
    pub index: Index,
    /// The mapping update, JSON.
    pub source: String,
}

/// What a batch of mapping tasks left beside its outcomes.
#[derive(Debug, Default)]
pub(super) struct MappingOut {
    /// The ack ids of the tasks that succeeded.
    pub(super) succeeded: Vec<u64>,
    /// The merge failures, by ack id; the outcome carries a stand-in.
    pub(super) failures: Vec<(u64, Failure)>,
    /// The ack ids of every task the batch ran.
    pub(super) ran: Vec<u64>,
}

/// `TimeValue.millis()`; a negative one (no time-out) is `None`.
fn millis(value: TimeValue) -> Option<u64> {
    if value.duration < 0 {
        return None;
    }
    let factor: u64 = match value.unit {
        0 => return u64::try_from(value.duration / 1_000_000).ok(),
        1 => return u64::try_from(value.duration / 1_000).ok(),
        2 => 1,
        3 => 1_000,
        4 => 60_000,
        5 => 3_600_000,
        _ => 86_400_000,
    };
    u64::try_from(value.duration)
        .ok()
        .map(|d| d.saturating_mul(factor))
}

/// The task's source, `put-mapping ` and the index as `Index.toString`
/// writes it.
fn source_of(index: &Index) -> String {
    // ALLOC: one source per queued task.
    format!("{SOURCE_PREFIX}[{}/{}]", index.name, index.uuid)
}

fn refusal(what: std::fmt::Arguments<'_>) -> MappingFailure {
    MappingFailure::Mapping(Failure::unsupported(format_args!("{REFUSED} {what} yet")))
}

fn illegal_argument(message: String) -> MappingFailure {
    MappingFailure::Task(TaskFailure::Exception {
        exception: "IllegalArgumentException",
        message,
    })
}

/// Why `index` may not take a mapping update before it is queued, by the
/// state the leader holds (`checkBlock`, the throttler).
fn checked(state: &ClusterState, index: &Index) -> Result<(), MappingFailure> {
    let blocks = &state.blocks;
    let blocked = blocks
        .global
        .as_slice()
        .iter()
        .chain(
            blocks
                .indices
                .get(index.name.as_str())
                .map(|set| set.as_slice())
                .unwrap_or_default(),
        )
        .any(|block| block.levels.contains(&METADATA_WRITE));
    if blocked {
        return Err(refusal(format_args!(
            "into index [{}] while a metadata_write block holds",
            index.name
        )));
    }
    Ok(())
}

/// The put-mapping throttling threshold: the transient setting, else the
/// persistent one, else the default; `None` when negative (or not a
/// number, which the Java's validation keeps out of the state).
fn threshold(state: &ClusterState) -> Option<u64> {
    let metadata = &state.metadata;
    let value = metadata
        .transient_settings
        .get(THROTTLING)
        .or_else(|| metadata.persistent_settings.get(THROTTLING));
    let threshold = match value {
        Some(value) => value.parse::<i64>().ok()?,
        None => DEFAULT_THRESHOLD,
    };
    u64::try_from(threshold).ok()
}

impl<P: PersistedState, S: ElectionStrategy, C> Leader<P, S, C> {
    /// Whether one more put-mapping task passes the threshold
    /// (`shouldThrottle`: the threshold is less than the queued and the
    /// incoming ones).
    fn throttled(&self) -> bool {
        let Some(threshold) = threshold(&self.applied) else {
            return false;
        };
        if usize::try_from(threshold).is_ok_and(|t| t >= self.limits.queued_tasks) {
            return false;
        }
        // Every queued put-mapping task has a wait.
        u64::try_from(self.acks.mapping.queued())
            .unwrap_or(u64::MAX)
            .saturating_add(1)
            > threshold
    }

    /// The request's index, or why it is answered before it is queued: in
    /// the Java's order, not leading (the transport action forwards),
    /// `validate`, `doExecute`'s concrete index, `checkBlock`, then the
    /// throttler and the queue's bound at submission.
    fn admit(&self, request: &PutMappingRequest) -> Result<Index, MappingFailure> {
        if self.life != Life::Leading {
            return Err(MappingFailure::Task(TaskFailure::NotClusterManager));
        }
        if let Some(message) = request.validation_failure() {
            return Err(illegal_argument(message));
        }
        let Some(index) = &request.concrete_index else {
            return Err(illegal_argument("concrete index missing".to_owned()));
        };
        checked(&self.applied, index)?;
        if self.throttled() {
            return Err(MappingFailure::Task(TaskFailure::Exception {
                exception: "ClusterManagerThrottlingException",
                message: "Throttling Exception : Limit exceeded for put-mapping".to_owned(),
            }));
        }
        if !self.service.has_room(1) || self.acks.len() >= self.limits.queued_tasks {
            return Err(MappingFailure::Task(TaskFailure::FailedToCommit(format!(
                "the cluster-manager task queue holds at most [{}] tasks",
                self.limits.queued_tasks
            ))));
        }
        let bytes = self
            .acks
            .mapping
            .queued_bytes()
            .saturating_add(request.source.len());
        if bytes > MAX_QUEUED_SOURCE_BYTES {
            return Err(MappingFailure::Task(TaskFailure::FailedToCommit(format!(
                "the queued mapping updates hold at most [{MAX_QUEUED_SOURCE_BYTES}] bytes"
            ))));
        }
        Ok(index.clone())
    }

    /// A mapping task's outcome: a success waits for its acks when its
    /// batch published, a failure is answered with the merge's exception
    /// when it has one.
    pub(super) fn mapping_answered(&mut self, ack: u64, result: Result<(), TaskFailure>) {
        match result {
            Ok(()) => self.acks.mapping.succeeded(ack, &mut self.effects),
            Err(failure) => {
                let kept = self.mapping_failures.iter().position(|(id, _)| *id == ack);
                let failure = match kept {
                    Some(at) => MappingFailure::Mapping(self.mapping_failures.swap_remove(at).1),
                    None => MappingFailure::Task(failure),
                };
                self.acks.mapping.fail(ack, failure, &mut self.effects);
            }
        }
    }

    /// `TransportAutoPutMappingAction`: queues the update (`HIGH`, timing
    /// out after the request's manager timeout), answered on `call` with
    /// [`Effect::MappingAnswer`]: acknowledged or not, or its failure. Not
    /// leading, or past the queue's bound, it fails `NotClusterManager`
    /// or `FailedToCommit`, which the host answers as the Java's sender
    /// retries on.
    pub fn auto_put_mapping(&mut self, request: PutMappingRequest, call: C, now_ms: u64) {
        let index = match self.admit(&request) {
            Ok(index) => index,
            Err(failure) => {
                self.effects.push_back(Effect::MappingAnswer {
                    call,
                    result: Err(failure),
                });
                return;
            }
        };
        // A time-out with no ack timeout set is ZERO in the Java.
        let ack_timeout_ms = millis(request.timeout).unwrap_or(0);
        let ack = self
            .acks
            .mapping
            .add(call, ack_timeout_ms, request.source.len());
        let source = source_of(&index);
        let task = LeaderTask::PutMapping {
            ack,
            // ALLOC: the request's index and source, one per task.
            task: Box::new(MappingTask {
                index: index.clone(),
                source: request.source,
            }),
        };
        let submitted = self.service.submit(
            TaskKey::PutMapping,
            Priority::High,
            &source,
            vec![task],
            now_ms,
            millis(request.cluster_manager_timeout),
        );
        // Room was checked; a refusal still answers the call.
        if let Err(refused) = submitted {
            // ALLOC: one message for a refused task.
            let message = format!("the cluster-manager task queue refused the task: {refused}");
            let failure = MappingFailure::Task(TaskFailure::FailedToCommit(message));
            self.acks.mapping.fail(ack, failure, &mut self.effects);
        }
        self.drive(now_ms);
    }
}

/// `getIndexSafe`: the index by name, its uuid checked.
fn index_safe<'a>(
    state: &'a ClusterState,
    index: &Index,
) -> Result<&'a IndexMetadata, TaskFailure> {
    let found = state.metadata.indices.get(index.name.as_str());
    match found {
        Some(metadata) if metadata.settings.get("index.uuid") == Some(index.uuid.as_str()) => {
            Ok(metadata)
        }
        _ => Err(TaskFailure::Exception {
            exception: "IndexNotFoundException",
            // ALLOC: one message per failed task.
            message: format!("no such index [{}]", index.name),
        }),
    }
}

/// `PutMappingExecutor.execute` over the batch's tasks, in order, each
/// over the state the one before it left.
pub(super) fn put_mappings<'a>(
    state: &ClusterState,
    tasks: impl Iterator<Item = (u64, &'a MappingTask)>,
    len: usize,
    out: &mut MappingOut,
) -> BatchResult {
    let mut current: Option<ClusterState> = None;
    // ALLOC: one outcome per task of the batch.
    let mut outcomes = Vec::with_capacity(len);
    for (ack, task) in tasks {
        out.ran.push(ack);
        let merged = merge(current.as_ref().unwrap_or(state), task);
        let outcome = match merged {
            Ok(None) => Ok(()),
            Ok(Some(applied)) => {
                let next = current.get_or_insert_with(|| state.clone());
                for applied in applied {
                    let name = applied.index.name.clone();
                    next.metadata.indices.insert_shared(name, applied.index);
                }
                Ok(())
            }
            Err(Merge::Task(failure)) => Err(failure),
            Err(Merge::Mapping(failure)) => Err(stand_in(out, ack, failure)),
        };
        if outcome.is_ok() {
            out.succeeded.push(ack);
        }
        outcomes.push(outcome);
    }
    BatchResult {
        state: current.map(|state| NextState {
            state,
            routing_changed: false,
            metadata_changed: true,
        }),
        outcomes,
    }
}

/// Why one task's merge failed.
enum Merge {
    Task(TaskFailure),
    Mapping(Failure),
}

/// `applyRequest` for one task over `state`.
fn merge(
    state: &ClusterState,
    task: &MappingTask,
) -> Result<Option<Vec<oss_stock_mapping::Applied>>, Merge> {
    let metadata = index_safe(state, &task.index).map_err(Merge::Task)?;
    if metadata.settings.get(COMPOSITE_INDEX) == Some("true") {
        return Err(Merge::Mapping(Failure::unsupported(format_args!(
            "{REFUSED} into composite index [{}] yet",
            task.index.name
        ))));
    }
    oss_stock_mapping::put_mapping(&[metadata], task.source.as_bytes(), MAX_SOURCE_BYTES)
        .map_err(Merge::Mapping)
}

/// Keeps a merge failure for the task's answer; its outcome carries the
/// class name and message.
fn stand_in(out: &mut MappingOut, ack: u64, failure: Failure) -> TaskFailure {
    let stand_in = TaskFailure::Exception {
        exception: failure.kind.java_name(),
        message: failure.message.clone(),
    };
    out.failures.push((ack, failure));
    stand_in
}

#[cfg(test)]
#[path = "mapping_tests.rs"]
mod tests;
