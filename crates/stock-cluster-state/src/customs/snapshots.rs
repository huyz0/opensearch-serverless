//! `snapshots`: the snapshots and clones in progress.
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/SnapshotsInProgress.java`
//! (`Entry`, `ShardSnapshotStatus`, `State`, `ShardState`),
//! `repositories/IndexId.java` and `repositories/RepositoryShardId.java` at
//! 3.10.0.

use oss_transport::stream::{Input, Output};

use super::common::{ShardId, Snapshot, SnapshotId, read_list, write_list};
use super::value::Value;
use crate::ctx::WireCtx;
use crate::error::StateError;
use crate::map::Map;
use crate::wire::generic::{GenericValue, read_map};

/// An index in a repository (`IndexId`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IndexId {
    /// The index's name.
    pub name: String,
    /// Its id in the repository.
    pub id: String,
    /// How its shard paths are laid out (`shardPathType`).
    pub shard_path_type: i32,
}

impl IndexId {
    fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(Self {
            name: input.string("an index id's name")?,
            id: input.string("an index id")?,
            shard_path_type: input.vint("an index id's path type")?,
        })
    }

    fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.string(&self.name)?;
        out.string(&self.id)?;
        Ok(out.vint(self.shard_path_type)?)
    }
}

/// A shard of an index in a repository (`RepositoryShardId`), a clone's key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RepositoryShardId {
    /// The index.
    pub index: IndexId,
    /// The shard number.
    pub shard: i32,
}

/// One shard's snapshot (`ShardSnapshotStatus`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardStatus {
    /// The node snapshotting it, when assigned.
    pub node_id: Option<String>,
    /// `ShardState`: 0 init, 2 success, 3 failed, 4 aborted, 5 missing,
    /// 6 waiting, 7 queued.
    pub state: u8,
    /// The shard's generation in the repository.
    pub generation: Option<String>,
    /// Why it failed.
    pub reason: Option<String>,
}

/// The state Java reads as `UNASSIGNED_QUEUED`.
const QUEUED: u8 = 7;

/// Three absent strings and a state.
const SHARD_STATUS_MIN: usize = 4;

impl ShardStatus {
    fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        let node_id = input.optional_string("a shard snapshot's node")?;
        let state = input.byte("a shard snapshot's state")?;
        if !matches!(state, 0 | 2..=7) {
            return Err(StateError::malformed(
                "a shard snapshot's state",
                "no shard snapshot state has this value",
            ));
        }
        let generation = input.optional_string("a shard snapshot's generation")?;
        let reason = input.optional_string("a shard snapshot's reason")?;
        if state == QUEUED {
            // Java reads a queued status as the shared UNASSIGNED_QUEUED and
            // drops the node, generation and reason it read.
            return Ok(Self {
                node_id: None,
                state,
                generation: None,
                reason: None,
            });
        }
        Ok(Self {
            node_id,
            state,
            generation,
            reason,
        })
    }

    fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.optional_string(self.node_id.as_deref())?;
        out.byte(self.state)?;
        out.optional_string(self.generation.as_deref())?;
        Ok(out.optional_string(self.reason.as_deref())?)
    }
}

/// A snapshot or clone in progress (`SnapshotsInProgress.Entry`).
#[derive(Debug, Clone, PartialEq)]
pub struct SnapshotEntry {
    /// The snapshot.
    pub snapshot: Snapshot,
    /// Whether it includes the cluster's global state.
    pub include_global_state: bool,
    /// Whether it may finish with missing shards.
    pub partial: bool,
    /// `State`: 0 init, 1 started, 2 success, 3 failed, 4 aborted, 5 partial.
    pub state: u8,
    /// The indices it covers.
    pub indices: Vec<IndexId>,
    /// Started, epoch milliseconds.
    pub start_time: i64,
    /// Each shard's snapshot.
    pub shards: Map<ShardId, ShardStatus>,
    /// The repository's state id when it started.
    pub repository_state_id: i64,
    /// Why it failed.
    pub failure: Option<String>,
    /// The user's metadata, a generic map or null.
    pub user_metadata: GenericValue,
    /// The version id of the node that started it.
    pub version: i32,
    /// The data streams it covers.
    pub data_streams: Vec<String>,
    /// The snapshot a clone copies from.
    pub source: Option<SnapshotId>,
    /// A clone's shards.
    pub clones: Map<RepositoryShardId, ShardStatus>,
    /// `remoteStoreIndexShallowCopy`.
    pub remote_store_shallow_copy: bool,
    /// `remoteStoreIndexShallowCopyV2`.
    pub remote_store_shallow_copy_v2: bool,
}

/// A snapshot (three strings), two flags, a state, a count, a long, a
/// count, a long, an absent failure, a null map, a version, a count, an
/// absent source, a count and two flags.
const ENTRY_MIN: usize = 32;

fn read_keyed<K: std::hash::Hash + Eq + Clone>(
    input: &mut Input<'_>,
    what: &'static str,
    mut key: impl FnMut(&mut Input<'_>) -> Result<K, StateError>,
) -> Result<Map<K, ShardStatus>, StateError> {
    // A key is at least two strings and a vint.
    let count = input.count(SHARD_STATUS_MIN.saturating_add(3), what)?;
    let mut map = Map::new();
    for _ in 0..count {
        let k = key(input)?;
        let status = ShardStatus::read(input)?;
        // Stricter than Java's readMap, where the last of a repeated key wins:
        // a stock node never writes one.
        if map.get(&k).is_some() {
            return Err(StateError::malformed(what, "a key appears twice"));
        }
        map.insert(k, status);
    }
    Ok(map)
}

fn write_keyed<K: std::hash::Hash + Eq + Clone>(
    out: &mut Output<'_>,
    map: &Map<K, ShardStatus>,
    mut key: impl FnMut(&mut Output<'_>, &K) -> Result<(), StateError>,
) -> Result<(), StateError> {
    out.count(map.len())?;
    for (k, status) in map.iter() {
        key(out, k)?;
        status.write(out)?;
    }
    Ok(())
}

impl SnapshotEntry {
    fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        let snapshot = Snapshot::read(input)?;
        let include_global_state = input.bool("a snapshot's global state flag")?;
        let partial = input.bool("a snapshot's partial flag")?;
        let state = input.byte("a snapshot's state")?;
        if state > 5 {
            return Err(StateError::malformed(
                "a snapshot's state",
                "no snapshot state has this value",
            ));
        }
        Ok(Self {
            snapshot,
            include_global_state,
            partial,
            state,
            indices: read_list(input, 3, "a snapshot's indices", IndexId::read)?,
            start_time: input.long("a snapshot's start time")?,
            shards: read_keyed(input, "a snapshot's shards", ShardId::read)?,
            repository_state_id: input.long("a snapshot's repository state id")?,
            failure: input.optional_string("a snapshot's failure")?,
            user_metadata: read_map(input)?,
            version: input.vint("a snapshot's version")?,
            data_streams: read_list(input, 1, "a snapshot's data streams", |i| {
                Ok(i.string("a snapshot's data stream")?)
            })?,
            source: if input.bool("a clone's source")? {
                Some(SnapshotId::read(input)?)
            } else {
                None
            },
            clones: read_keyed(input, "a clone's shards", |i| {
                Ok(RepositoryShardId {
                    index: IndexId::read(i)?,
                    shard: i.vint("a clone's shard")?,
                })
            })?,
            remote_store_shallow_copy: input.bool("a snapshot's shallow copy flag")?,
            remote_store_shallow_copy_v2: input.bool("a snapshot's shallow copy v2 flag")?,
        })
    }

    fn write(out: &mut Output<'_>, entry: &Self) -> Result<(), StateError> {
        entry.snapshot.write(out)?;
        out.bool(entry.include_global_state)?;
        out.bool(entry.partial)?;
        out.byte(entry.state)?;
        write_list(out, &entry.indices, |o, i| i.write(o))?;
        out.long(entry.start_time)?;
        write_keyed(out, &entry.shards, |o, k| k.write(o))?;
        out.long(entry.repository_state_id)?;
        out.optional_string(entry.failure.as_deref())?;
        entry.user_metadata.write(out)?;
        out.vint(entry.version)?;
        write_list(out, &entry.data_streams, |o, d| Ok(o.string(d)?))?;
        match &entry.source {
            None => out.bool(false)?,
            Some(source) => {
                out.bool(true)?;
                source.write(out)?;
            }
        }
        write_keyed(out, &entry.clones, |o, k| {
            k.index.write(o)?;
            Ok(o.vint(k.shard)?)
        })?;
        out.bool(entry.remote_store_shallow_copy)?;
        Ok(out.bool(entry.remote_store_shallow_copy_v2)?)
    }
}

/// `SnapshotsInProgress`: the entries, in start order.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Snapshots {
    /// The entries.
    pub entries: Vec<SnapshotEntry>,
}

impl Value for Snapshots {
    const NAME: &'static str = "snapshots";

    fn read(input: &mut Input<'_>, _: &WireCtx<'_>) -> Result<Self, StateError> {
        Ok(Self {
            entries: read_list(input, ENTRY_MIN, "snapshots", SnapshotEntry::read)?,
        })
    }

    fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
        write_list(out, &self.entries, SnapshotEntry::write)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_queued_shard_reads_as_java_does_without_node_generation_or_reason() {
        let mut buf = Vec::new();
        let mut out = Output::new(&mut buf, 1 << 10);
        out.optional_string(Some("node")).unwrap();
        out.byte(QUEUED).unwrap();
        out.optional_string(Some("gen")).unwrap();
        out.optional_string(Some("why")).unwrap();
        let status = ShardStatus::read(&mut Input::new(&buf)).unwrap();
        assert_eq!(
            status,
            ShardStatus {
                node_id: None,
                state: QUEUED,
                generation: None,
                reason: None,
            }
        );
        // Any other state keeps all three.
        buf[6] = 3;
        let status = ShardStatus::read(&mut Input::new(&buf)).unwrap();
        assert_eq!(status.node_id.as_deref(), Some("node"));
        assert_eq!(status.generation.as_deref(), Some("gen"));
        assert_eq!(status.reason.as_deref(), Some("why"));
    }
}
