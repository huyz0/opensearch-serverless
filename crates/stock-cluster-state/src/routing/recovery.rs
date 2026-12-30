//! Where a shard copy recovers from (`RecoverySource`).
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/routing/RecoverySource.java`,
//! `snapshots/Snapshot.java`, `SnapshotId.java` and `repositories/IndexId.java`
//! at 3.10.0.

use oss_transport::stream::{Input, Output};

use crate::error::StateError;

const WHAT: &str = "a recovery source";

/// `IndexId`: an index in a snapshot repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexId {
    /// The index name.
    pub name: String,
    /// Its id in the repository.
    pub id: String,
    /// The shard path type.
    pub shard_path_type: i32,
}

impl IndexId {
    fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(Self {
            name: input.string(WHAT)?,
            id: input.string(WHAT)?,
            shard_path_type: input.vint(WHAT)?,
        })
    }

    fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.string(&self.name)?;
        out.string(&self.id)?;
        Ok(out.vint(self.shard_path_type)?)
    }
}

/// A snapshot recovery's source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotSource {
    /// The restore's uuid.
    pub restore_uuid: String,
    /// The repository.
    pub repository: String,
    /// The snapshot's name.
    pub snapshot_name: String,
    /// The snapshot's uuid.
    pub snapshot_uuid: String,
    /// The version that took the snapshot, as `writeVersion` wrote it (the masked wire id).
    pub version: i32,
    /// The index in the repository.
    pub index: IndexId,
    /// Whether it is a searchable snapshot.
    pub searchable: bool,
    /// Whether it is a shallow copy of a remote store index.
    pub remote_store_shallow_copy: bool,
    /// The remote segment store repository, for a shallow copy.
    pub source_remote_store_repository: Option<String>,
    /// The remote translog repository.
    pub source_remote_translog_repository: Option<String>,
    /// The pinned timestamp.
    pub pinned_timestamp: i64,
}

/// `RecoverySource`, by `Type` ordinal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoverySource {
    /// 0: a new, empty shard.
    EmptyStore,
    /// 1: the shard's own files.
    ExistingStore {
        /// Whether a new history uuid is made (a forced stale primary).
        bootstrap_new_history_uuid: bool,
    },
    /// 2: a peer copy.
    Peer,
    /// 3: a snapshot.
    Snapshot(Box<SnapshotSource>),
    /// 4: other shards of the node (shrink, split, clone).
    LocalShards,
    /// 5: a remote store.
    RemoteStore {
        /// The restore's uuid.
        restore_uuid: String,
        /// The version, as written (the masked wire id).
        version: i32,
        /// The index.
        index: IndexId,
    },
    /// 6: an in-place shard split.
    InPlaceSplitShard,
}

impl RecoverySource {
    /// `RecoverySource.readFrom`.
    ///
    /// # Errors
    ///
    /// As the stream reads; malformed for a type past the last.
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(match input.byte(WHAT)? {
            0 => Self::EmptyStore,
            1 => Self::ExistingStore {
                bootstrap_new_history_uuid: input.bool(WHAT)?,
            },
            2 => Self::Peer,
            3 => Self::Snapshot(Box::new(SnapshotSource {
                restore_uuid: input.string(WHAT)?,
                repository: input.string(WHAT)?,
                snapshot_name: input.string(WHAT)?,
                snapshot_uuid: input.string(WHAT)?,
                version: input.vint(WHAT)?,
                index: IndexId::read(input)?,
                searchable: input.bool(WHAT)?,
                remote_store_shallow_copy: input.bool(WHAT)?,
                source_remote_store_repository: input.optional_string(WHAT)?,
                source_remote_translog_repository: input.optional_string(WHAT)?,
                pinned_timestamp: input.long(WHAT)?,
            })),
            4 => Self::LocalShards,
            5 => Self::RemoteStore {
                restore_uuid: input.string(WHAT)?,
                version: input.vint(WHAT)?,
                index: IndexId::read(input)?,
            },
            6 => Self::InPlaceSplitShard,
            _ => return Err(StateError::malformed(WHAT, "a type past the last")),
        })
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        match self {
            Self::EmptyStore => out.byte(0)?,
            Self::ExistingStore {
                bootstrap_new_history_uuid,
            } => {
                out.byte(1)?;
                out.bool(*bootstrap_new_history_uuid)?;
            }
            Self::Peer => out.byte(2)?,
            Self::Snapshot(s) => {
                out.byte(3)?;
                out.string(&s.restore_uuid)?;
                out.string(&s.repository)?;
                out.string(&s.snapshot_name)?;
                out.string(&s.snapshot_uuid)?;
                out.vint(s.version)?;
                s.index.write(out)?;
                out.bool(s.searchable)?;
                out.bool(s.remote_store_shallow_copy)?;
                out.optional_string(s.source_remote_store_repository.as_deref())?;
                out.optional_string(s.source_remote_translog_repository.as_deref())?;
                out.long(s.pinned_timestamp)?;
            }
            Self::LocalShards => out.byte(4)?,
            Self::RemoteStore {
                restore_uuid,
                version,
                index,
            } => {
                out.byte(5)?;
                out.string(restore_uuid)?;
                out.vint(*version)?;
                index.write(out)?;
            }
            Self::InPlaceSplitShard => out.byte(6)?,
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_source_round_trips_and_a_bad_type_is_refused() {
        let index = IndexId {
            name: "i".into(),
            id: "x".into(),
            shard_path_type: 1,
        };
        let sources = [
            RecoverySource::EmptyStore,
            RecoverySource::ExistingStore {
                bootstrap_new_history_uuid: true,
            },
            RecoverySource::Peer,
            RecoverySource::Snapshot(Box::new(SnapshotSource {
                restore_uuid: "r".into(),
                repository: "repo".into(),
                snapshot_name: "s".into(),
                snapshot_uuid: "u".into(),
                version: 3_100_099,
                index: index.clone(),
                searchable: false,
                remote_store_shallow_copy: true,
                source_remote_store_repository: Some("rs".into()),
                source_remote_translog_repository: None,
                pinned_timestamp: 9,
            })),
            RecoverySource::LocalShards,
            RecoverySource::RemoteStore {
                restore_uuid: "r".into(),
                version: 1,
                index,
            },
            RecoverySource::InPlaceSplitShard,
        ];
        for source in sources {
            let mut buf = Vec::new();
            source.write(&mut Output::new(&mut buf, 1024)).unwrap();
            let mut input = Input::new(&buf);
            assert_eq!(RecoverySource::read(&mut input).unwrap(), source);
            assert_eq!(input.remaining(), 0);
        }
        assert!(RecoverySource::read(&mut Input::new(&[7])).is_err());
    }
}
