//! Cross-cluster replication's metadata customs: `replication_metadata`,
//! each follower index's replication parameters, and
//! `bulk_replication_task`, the one bulk start, pause, resume or stop in
//! progress.
//!
//! Ported from the cross-cluster-replication plugin at 3.10.0:
//! `src/main/kotlin/org/opensearch/replication/metadata/state/ReplicationStateMetadata.kt`
//! and `BulkReplicationTaskMetadata.kt`.

use oss_transport::stream::{Input, Output};
use oss_transport::version::WireVersion;

use super::common::{read_list, read_string_map, write_list, write_string_map};
use super::value::{MapValue, Value};
use crate::ctx::WireCtx;
use crate::error::StateError;
use crate::map::Map;

/// `getMinimalSupportedVersion` of both customs.
const V_2_0_0: WireVersion = WireVersion::from_id(2_000_099);

/// `ReplicationStateMetadata`: each follower index's parameters, a
/// string map, by index name.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ReplicationStates {
    /// The parameters, by follower index.
    pub details: Map<String, Map<String, String>>,
}

fn read_params(input: &mut Input<'_>) -> Result<Map<String, String>, StateError> {
    read_string_map(input, 1, "a follower's replication params", |i| {
        Ok(i.string("a replication param")?)
    })
}

fn write_params(out: &mut Output<'_>, params: &Map<String, String>) -> Result<(), StateError> {
    write_string_map(out, params, |o, v| Ok(o.string(v)?))
}

impl Value for ReplicationStates {
    const NAME: &'static str = "replication_metadata";
    const MIN_VERSION: WireVersion = V_2_0_0;

    fn read(input: &mut Input<'_>, _: &WireCtx<'_>) -> Result<Self, StateError> {
        Ok(Self {
            details: read_string_map(input, 1, "replication states", read_params)?,
        })
    }

    fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
        write_string_map(out, &self.details, write_params)
    }
}

impl MapValue for ReplicationStates {
    type Entry = Map<String, String>;
    const DIFFABLE: bool = false;

    fn entries(&self) -> &Map<String, Map<String, String>> {
        &self.details
    }

    fn from_entries(details: Map<String, Map<String, String>>) -> Self {
        Self { details }
    }

    fn read_entry(input: &mut Input<'_>) -> Result<Map<String, String>, StateError> {
        read_params(input)
    }

    fn write_entry(entry: &Map<String, String>, out: &mut Output<'_>) -> Result<(), StateError> {
        write_params(out, entry)
    }
}

/// One index a bulk operation failed on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedIndex {
    /// The index.
    pub index: String,
    /// Why.
    pub reason: String,
}

/// `BulkTaskState`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BulkTask {
    /// Its task id.
    pub task_id: String,
    /// What it does (start, pause, resume or stop).
    pub operation_type: String,
    /// The index pattern it covers.
    pub pattern: String,
    /// Started, epoch milliseconds.
    pub start_time: i64,
    /// Indices done.
    pub num_success: i32,
    /// Indices failed.
    pub num_failed: i32,
    /// Indices left.
    pub num_pending: i32,
    /// Indices cancelled.
    pub num_cancelled: i32,
    /// The failures.
    pub failed_indices: Vec<FailedIndex>,
}

impl BulkTask {
    fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(Self {
            task_id: input.string("a bulk task's id")?,
            operation_type: input.string("a bulk task's operation")?,
            pattern: input.string("a bulk task's pattern")?,
            start_time: input.long("a bulk task's start time")?,
            num_success: input.int("a bulk task's successes")?,
            num_failed: input.int("a bulk task's failures")?,
            num_pending: input.int("a bulk task's pending count")?,
            num_cancelled: input.int("a bulk task's cancellations")?,
            failed_indices: read_list(input, 2, "a bulk task's failed indices", |i| {
                Ok(FailedIndex {
                    index: i.string("a failed index")?,
                    reason: i.string("a failed index's reason")?,
                })
            })?,
        })
    }

    fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.string(&self.task_id)?;
        out.string(&self.operation_type)?;
        out.string(&self.pattern)?;
        out.long(self.start_time)?;
        out.int(self.num_success)?;
        out.int(self.num_failed)?;
        out.int(self.num_pending)?;
        out.int(self.num_cancelled)?;
        write_list(out, &self.failed_indices, |o, f| {
            o.string(&f.index)?;
            Ok(o.string(&f.reason)?)
        })
    }
}

/// `BulkReplicationTaskMetadata`: the bulk task in progress, if any.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BulkReplication {
    /// The task.
    pub task: Option<BulkTask>,
}

impl Value for BulkReplication {
    const NAME: &'static str = "bulk_replication_task";
    const MIN_VERSION: WireVersion = V_2_0_0;

    fn read(input: &mut Input<'_>, _: &WireCtx<'_>) -> Result<Self, StateError> {
        Ok(Self {
            task: if input.bool("a bulk replication task")? {
                Some(BulkTask::read(input)?)
            } else {
                None
            },
        })
    }

    fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
        out.bool(self.task.is_some())?;
        if let Some(task) = &self.task {
            task.write(out)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::custom::CustomScope;
    use crate::customs::registry;

    /// Java's `NonDiffableValueSerializer.readDiff` throws: a changed
    /// follower is always an upsert.
    #[test]
    fn a_follower_entry_diff_is_refused() {
        let registry = registry();
        let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
        let codec = registry
            .codec(CustomScope::Metadata, ReplicationStates::NAME)
            .unwrap();
        let mut buf = Vec::new();
        let mut out = Output::new(&mut buf, 1 << 10);
        out.count(0).unwrap();
        out.count(1).unwrap();
        out.string("follower-a").unwrap();
        out.bool(false).unwrap();
        out.count(0).unwrap();
        let refused = codec.read_diff(&mut Input::new(&buf), &ctx).unwrap_err();
        assert!(refused.to_string().contains("never diffed"), "{refused}");
    }

    #[test]
    fn a_bulk_task_diff_is_the_value_after_and_needs_the_same_custom() {
        let registry = registry();
        let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
        let codec = registry
            .codec(CustomScope::Metadata, BulkReplication::NAME)
            .unwrap();
        let diff = codec.read_diff(&mut Input::new(&[0]), &ctx).unwrap();
        assert_eq!(diff.minimal_supported_version(), V_2_0_0);
        let before = BulkReplication {
            task: Some(BulkTask {
                task_id: "t".to_owned(),
                operation_type: "STOP".to_owned(),
                pattern: "p".to_owned(),
                start_time: 1,
                num_success: 0,
                num_failed: 0,
                num_pending: 1,
                num_cancelled: 0,
                failed_indices: Vec::new(),
            }),
        };
        let after = diff.apply(&before).unwrap();
        assert!(after.eq_custom(&BulkReplication::default()));
        assert!(diff.apply(&ReplicationStates::default()).is_err());
        assert!(format!("{:?}", diff.clone_diff()).contains("WholeDiff"));
    }
}
