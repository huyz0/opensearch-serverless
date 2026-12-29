//! The migration settings (ADR 0220 item 12): persisted cluster settings,
//! dynamic, read when a migration starts; a request may lower them for
//! itself. None is read from the environment.

use oss_types::settings::{LongSetting, Scope, Setting};

/// `serverless.migration.max_shards_per_node`: source shards one node
/// copies at once.
pub const MAX_SHARDS_PER_NODE: LongSetting = LongSetting::new(
    "serverless.migration.max_shards_per_node",
    1,
    1,
    64,
    Scope::Node,
    "How many source shards of migrations one node copies at once.",
)
.dynamic();

/// `serverless.migration.max_running`: migrations one node runs at once.
pub const MAX_RUNNING: LongSetting = LongSetting::new(
    "serverless.migration.max_running",
    4,
    1,
    64,
    Scope::Node,
    "How many migrations one node runs at once; a further start waits in the node's queue (serverless.migration.max_queued), or is refused with a 429 when that is full or 0.",
)
.dynamic();

/// `serverless.migration.hold_millis`: the longest a cutover holds the
/// source's writes.
pub const HOLD_MILLIS: LongSetting = LongSetting::new(
    "serverless.migration.hold_millis",
    5_000,
    1,
    60_000,
    Scope::Node,
    "Milliseconds a migration's cutover may hold a source shard's writes; past it the cutover is abandoned and tried again.",
)
.dynamic();

/// `serverless.migration.converge_ops`: tail records left before a shard
/// is ready for cutover.
pub const CONVERGE_OPS: LongSetting = LongSetting::new(
    "serverless.migration.converge_ops",
    500,
    0,
    1_000_000,
    Scope::Node,
    "How few unread tail records a source shard must have left before a migration's cutover holds its writes.",
)
.dynamic();

/// `serverless.migration.max_rounds`: tail rounds before a shard that
/// does not converge fails the migration.
pub const MAX_ROUNDS: LongSetting = LongSetting::new(
    "serverless.migration.max_rounds",
    1_000,
    1,
    1_000_000,
    Scope::Node,
    "How many tail rounds a source shard may take to converge before the migration fails.",
)
.dynamic();

/// `serverless.migration.bulk_docs`: documents in one bulk to the target.
pub const BULK_DOCS: LongSetting = LongSetting::new(
    "serverless.migration.bulk_docs",
    500,
    1,
    1_000,
    Scope::Node,
    "How many documents a migration writes to its target in one bulk.",
)
.dynamic();

/// `serverless.migration.bulk_bytes`: source bytes in one bulk.
pub const BULK_BYTES: LongSetting = LongSetting::new(
    "serverless.migration.bulk_bytes",
    4 << 20,
    1 << 10,
    64 << 20,
    Scope::Node,
    "The most source bytes a migration writes to its target in one bulk.",
)
.dynamic();

/// `serverless.migration.checkpoint_bytes`: bytes copied between two
/// writes of a migration's record.
pub const CHECKPOINT_BYTES: LongSetting = LongSetting::new(
    "serverless.migration.checkpoint_bytes",
    64 << 20,
    1 << 20,
    1 << 40,
    Scope::Node,
    "Bytes a migration copies between two writes of its progress to its record; requests scale with bytes, never with time.",
)
.dynamic();

/// `serverless.migration.pin_millis`: the longest a source shard's log
/// records stay pinned between two reads of its tail, the copy being the
/// first.
pub const PIN_MILLIS: LongSetting = LongSetting::new(
    "serverless.migration.pin_millis",
    1_800_000,
    1_000,
    86_400_000,
    Scope::Node,
    "Milliseconds a migration may keep a source shard's log records pinned between two reads of its tail, the copy being the first; past it the migration fails naming this setting.",
)
.dynamic();

/// `serverless.migration.max_pinned_blobs`: the most node-log blobs the
/// node may write between two reads of a migration's tail, the copy being
/// the first.
pub const MAX_PINNED_BLOBS: LongSetting = LongSetting::new(
    "serverless.migration.max_pinned_blobs",
    1 << 20,
    64,
    1 << 30,
    Scope::Node,
    "The most node-log blobs the node may write between two reads of a migration's source tail, the copy being the first; past it the migration fails naming this setting.",
)
.dynamic();

/// `serverless.migration.guard_millis`: how long a source sends the writes
/// of a cut-over migration's subset to its target.
pub const GUARD_MILLIS: LongSetting = LongSetting::new(
    "serverless.migration.guard_millis",
    300_000,
    1_000,
    86_400_000,
    Scope::Node,
    "Milliseconds after a migration's cutover in which writes reaching the source go where the subset rule sends them; at least the alias propagation window.",
)
.dynamic();

/// `serverless.migration.max_attempts`: the times a failed run is resumed
/// on its own.
pub const MAX_ATTEMPTS: LongSetting = LongSetting::new(
    "serverless.migration.max_attempts",
    3,
    0,
    100,
    Scope::Node,
    "How many times a run that failed for a reason that may pass (its node's lease, its pin, the store, a fence held too long) is resumed on its own, backing off; 0 resumes none.",
)
.dynamic();

/// `serverless.migration.retry_millis`: the wait before a failed run's
/// first resume on its own.
pub const RETRY_MILLIS: LongSetting = LongSetting::new(
    "serverless.migration.retry_millis",
    30_000,
    100,
    600_000,
    Scope::Node,
    "How long a run that failed for a reason that may pass waits before it is resumed on its own; the wait doubles each attempt, to at most ten minutes.",
)
.dynamic();

/// `serverless.migration.max_queued`: starts one node keeps waiting for a
/// free slot once `max_running` run.
pub const MAX_QUEUED: LongSetting = LongSetting::new(
    "serverless.migration.max_queued",
    1_000,
    0,
    100_000,
    Scope::Node,
    "How many migration starts one node keeps waiting for a free slot once max_running run, started fairly across tenants; past it, or at 0, a start is refused with a 429.",
)
.dynamic();

/// `serverless.migration.max_queued_per_tenant`: starts of one tenant one
/// node keeps waiting.
pub const MAX_QUEUED_PER_TENANT: LongSetting = LongSetting::new(
    "serverless.migration.max_queued_per_tenant",
    100,
    1,
    100_000,
    Scope::Node,
    "How many migration starts of one tenant (its source's bucket group, else the source index) one node keeps waiting; past it that tenant's start is refused with a 429, so one tenant cannot fill the queue.",
)
.dynamic();

/// Every migration setting, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    MAX_SHARDS_PER_NODE.setting(),
    MAX_RUNNING.setting(),
    HOLD_MILLIS.setting(),
    CONVERGE_OPS.setting(),
    MAX_ROUNDS.setting(),
    BULK_DOCS.setting(),
    BULK_BYTES.setting(),
    CHECKPOINT_BYTES.setting(),
    PIN_MILLIS.setting(),
    MAX_PINNED_BLOBS.setting(),
    GUARD_MILLIS.setting(),
    MAX_ATTEMPTS.setting(),
    RETRY_MILLIS.setting(),
    MAX_QUEUED.setting(),
    MAX_QUEUED_PER_TENANT.setting(),
];

#[cfg(test)]
mod tests {
    use super::SETTINGS;

    #[test]
    fn every_setting_is_dynamic_and_named_under_migration() {
        assert_eq!(SETTINGS.len(), 15);
        for s in SETTINGS {
            assert!(s.key.starts_with("serverless.migration."), "{}", s.key);
            assert!(s.dynamic, "{} is not dynamic", s.key);
            assert!(
                s.check("0").is_err()
                    || s.key.ends_with("converge_ops")
                    || s.key.ends_with("max_attempts")
                    || s.key.ends_with("max_queued"),
                "{} takes 0",
                s.key
            );
        }
    }
}
