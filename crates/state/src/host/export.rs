//! A replica's snapshot handed out for a backup, and a group seeded from
//! one ([ADR 0910]).
//!
//! [ADR 0910]: ../../../../docs/adr/0910-the-state-role-backs-up-its-groups-to-an-object-store.md

use std::sync::Arc;

use super::{Host, HostError, write_identity};
use crate::command::NodeId;
use crate::disk::{Disk, DiskFile};
use crate::range::RangeState;
use crate::snapshot::{self, Meta};

/// A durable snapshot of one replica, for copying out.
pub struct Export {
    /// What the file records.
    pub meta: Meta,
    /// The group's bounds as of the snapshot.
    pub range: RangeState,
    /// The file, held open: a later prune unlinks its name, not its bytes.
    pub file: Arc<dyn DiskFile>,
    /// Its length.
    pub len: u64,
}

impl std::fmt::Debug for Export {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Export")
            .field("meta", &self.meta)
            .field("range", &self.range)
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

impl Host {
    /// The newest snapshot of this replica, taken now when anything was
    /// applied since the last one (the ordinary snapshot path: the log is
    /// compacted behind it), so a backup is as fresh as the replica.
    ///
    /// # Errors
    /// The disk failed or the file does not read back; the host is
    /// finished, as for any disk error.
    pub fn export(&mut self) -> Result<Export, HostError> {
        if self.failed {
            return Err(HostError::Io(std::io::Error::other(
                "the host failed earlier",
            )));
        }
        if let Some(index) = self.writing {
            // The caller reports the snapshot written first.
            return Err(HostError::Io(std::io::Error::other(format!(
                "snapshot {index} is still being written"
            ))));
        }
        let done = self.export_now();
        if done.is_err() {
            self.failed = true;
        }
        done
    }

    fn export_now(&mut self) -> Result<Export, HostError> {
        let (index, term, digest, members) = self.raft.snapshot_point();
        let covered = self.raft.snapshot_index();
        if index > covered || !self.has_snapshot(covered)? {
            let meta = Meta {
                index,
                term,
                digest,
                members,
            };
            snapshot::write(self.disk.as_ref(), meta, self.raft.kv(), true)?;
            self.cut(index)?;
        }
        let at = self.raft.snapshot_index();
        let file = self.disk.open(&snapshot::name(at), false)?;
        let (meta, range) = snapshot::read_head(file.as_ref())
            .ok_or_else(|| HostError::Corrupt(format!("snapshot {at} does not read back")))?;
        let len = file.len()?;
        Ok(Export {
            meta,
            range,
            file,
            len,
        })
    }

    // Whether a snapshot file covers `index` (a fresh group has none).
    fn has_snapshot(&self, index: u64) -> Result<bool, HostError> {
        Ok(index > 0 && self.disk.names()?.contains(&snapshot::name(index)))
    }

    /// Writes `kv` as the first snapshot of replica `id` at `meta` into an
    /// unused `disk`, then its identity with the voters of `meta`, so that
    /// [`Host::open`] starts from it: a group restored from a backup.
    /// [`Host::seed`] is this at index 1, term 1.
    ///
    /// # Errors
    /// The disk failed, or the configuration has no voters or does not
    /// hold together.
    pub fn seed_at(
        disk: &dyn Disk,
        id: NodeId,
        meta: Meta,
        kv: &crate::kv::Kv,
    ) -> Result<(), HostError> {
        let voters: Vec<NodeId> = meta.members.voters.iter().copied().collect();
        if voters.is_empty() || !meta.members.check() || meta.index == 0 {
            return Err(HostError::Corrupt(
                "a seed needs one to seven distinct voters and an index".into(),
            ));
        }
        snapshot::write(disk, meta, kv, true)?;
        write_identity(disk, id, &voters)?;
        Ok(disk.sync_dir()?)
    }
}
