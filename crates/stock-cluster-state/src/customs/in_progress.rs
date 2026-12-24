//! The cluster customs of repository work under way: `repository_cleanup`,
//! `snapshot_deletions` and `restore`.
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/RepositoryCleanupInProgress.java`,
//! `cluster/SnapshotDeletionsInProgress.java` and `cluster/RestoreInProgress.java`
//! at 3.10.0.

use oss_transport::stream::{Input, Output};

use super::common::{
    ShardId, Snapshot, SnapshotId, insert_unique, read_list, read_state_byte, write_list,
};
use super::value::Value;
use crate::ctx::WireCtx;
use crate::error::StateError;
use crate::map::Map;

/// A repository being cleaned up (`RepositoryCleanupInProgress.Entry`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cleanup {
    /// The repository.
    pub repository: String,
    /// Its state id when the cleanup started.
    pub repository_state_id: i64,
}

/// A repository and a long.
const CLEANUP_MIN: usize = 9;

/// `RepositoryCleanupInProgress`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Cleanups {
    /// The cleanups.
    pub entries: Vec<Cleanup>,
}

impl Value for Cleanups {
    const NAME: &'static str = "repository_cleanup";

    fn read(input: &mut Input<'_>, _: &WireCtx<'_>) -> Result<Self, StateError> {
        Ok(Self {
            entries: read_list(input, CLEANUP_MIN, "repository cleanups", |i| {
                Ok(Cleanup {
                    repository: i.string("a cleanup's repository")?,
                    repository_state_id: i.long("a cleanup's state id")?,
                })
            })?,
        })
    }

    fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
        write_list(out, &self.entries, |o, e| {
            o.string(&e.repository)?;
            Ok(o.long(e.repository_state_id)?)
        })
    }
}

/// A snapshot deletion (`SnapshotDeletionsInProgress.Entry`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deletion {
    /// The repository.
    pub repository: String,
    /// The snapshots it deletes.
    pub snapshots: Vec<SnapshotId>,
    /// Started, epoch milliseconds.
    pub start_time: i64,
    /// The repository's state id.
    pub repository_state_id: i64,
    /// 0 waiting, 1 started.
    pub state: u8,
    /// The deletion's uuid.
    pub uuid: String,
}

/// A repository, a snapshot count, a vlong, a long, a state and a uuid.
const DELETION_MIN: usize = 13;

/// `SnapshotDeletionsInProgress`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Deletions {
    /// The deletions, in queue order.
    pub entries: Vec<Deletion>,
}

impl Deletion {
    fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(Self {
            repository: input.string("a deletion's repository")?,
            snapshots: read_list(input, 2, "a deletion's snapshots", SnapshotId::read)?,
            start_time: input.vlong("a deletion's start time")?,
            repository_state_id: input.long("a deletion's state id")?,
            state: read_state_byte(input, 1, "a deletion's state")?,
            uuid: input.string("a deletion's uuid")?,
        })
    }

    fn write(out: &mut Output<'_>, deletion: &Self) -> Result<(), StateError> {
        out.string(&deletion.repository)?;
        write_list(out, &deletion.snapshots, |o, s| s.write(o))?;
        out.vlong(deletion.start_time)?;
        out.long(deletion.repository_state_id)?;
        out.byte(deletion.state)?;
        Ok(out.string(&deletion.uuid)?)
    }
}

impl Value for Deletions {
    const NAME: &'static str = "snapshot_deletions";

    fn read(input: &mut Input<'_>, _: &WireCtx<'_>) -> Result<Self, StateError> {
        Ok(Self {
            entries: read_list(input, DELETION_MIN, "snapshot deletions", Deletion::read)?,
        })
    }

    fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
        write_list(out, &self.entries, Deletion::write)
    }
}

/// One shard's restore (`RestoreInProgress.ShardRestoreStatus`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardRestore {
    /// The node restoring it, when assigned.
    pub node_id: Option<String>,
    /// 0 init, 1 started, 2 success, 3 failure.
    pub state: u8,
    /// Why it failed, when it did.
    pub reason: Option<String>,
}

/// A restore (`RestoreInProgress.Entry`).
#[derive(Debug, Clone, PartialEq)]
pub struct Restore {
    /// The snapshot restored.
    pub snapshot: Snapshot,
    /// 0 init, 1 started, 2 success, 3 failure.
    pub state: u8,
    /// The indices restored.
    pub indices: Vec<String>,
    /// Each shard's restore.
    pub shards: Map<ShardId, ShardRestore>,
}

/// `RestoreInProgress`: restores by uuid.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Restores {
    /// The restores.
    pub entries: Map<String, Restore>,
}

/// A shard id (two strings, a vint) and a status (two absent strings, a byte).
const SHARD_RESTORE_MIN: usize = 6;
/// A uuid, a snapshot (three strings), a state and two counts.
const RESTORE_MIN: usize = 7;

impl Restore {
    fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        let snapshot = Snapshot::read(input)?;
        let state = read_state_byte(input, 3, "a restore's state")?;
        let indices = read_list(input, 1, "a restore's indices", |i| {
            Ok(i.string("a restored index")?)
        })?;
        let count = input.count(SHARD_RESTORE_MIN, "a restore's shards")?;
        let mut shards = Map::new();
        for _ in 0..count {
            let shard = ShardId::read(input)?;
            let status = ShardRestore {
                node_id: input.optional_string("a shard restore's node")?,
                state: read_state_byte(input, 3, "a shard restore's state")?,
                reason: input.optional_string("a shard restore's reason")?,
            };
            if shards.get(&shard).is_some() {
                return Err(StateError::malformed(
                    "a restore's shards",
                    "a key appears twice",
                ));
            }
            shards.insert(shard, status);
        }
        Ok(Self {
            snapshot,
            state,
            indices,
            shards,
        })
    }

    fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        self.snapshot.write(out)?;
        out.byte(self.state)?;
        write_list(out, &self.indices, |o, i| Ok(o.string(i)?))?;
        out.count(self.shards.len())?;
        for (shard, status) in self.shards.iter() {
            shard.write(out)?;
            out.optional_string(status.node_id.as_deref())?;
            out.byte(status.state)?;
            out.optional_string(status.reason.as_deref())?;
        }
        Ok(())
    }
}

impl Value for Restores {
    const NAME: &'static str = "restore";

    fn read(input: &mut Input<'_>, _: &WireCtx<'_>) -> Result<Self, StateError> {
        let count = input.count(RESTORE_MIN, "restores")?;
        let mut entries = Map::new();
        for _ in 0..count {
            let uuid = input.string("a restore's uuid")?;
            insert_unique(&mut entries, uuid, Restore::read(input)?, "restores")?;
        }
        Ok(Self { entries })
    }

    fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
        out.count(self.entries.len())?;
        for (uuid, restore) in self.entries.iter() {
            out.string(uuid)?;
            restore.write(out)?;
        }
        Ok(())
    }
}
