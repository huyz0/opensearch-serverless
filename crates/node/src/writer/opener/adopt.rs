//! Heads this process holds without having taken them: a shard that slept
//! here, and a shard another node handed to this one. Each is opened from
//! one head read and no swap, so this process never takes its own head and
//! names itself among the writers, which would fence its own live log.
//! Docs: docs/specs/placement-warm-move.

use std::collections::HashSet;

use lucene_store::Directory;

use oss_blob::BlobStore;
use oss_format::{CommitManifest, ShardHead, ShardRef};
use oss_writer::bulk::IndexInfo;
use oss_writer::takeover::{
    FileAt, Reads, restore_files_as, restore_files_fanned, restore_value_as, restore_value_fanned,
};

use super::super::hibernate::Slept;
use super::super::prepare::standby::Standby;
use super::super::takeover::Opening;
use super::super::{OpenRefused, lock};
use super::{HeadOpener, WriterRole};

/// The most bytes a hand-over's open fetches beyond its standby; past it the
/// shard opens from the whole commit.
pub const WARM_FETCH_MAX_BYTES: u64 = 64 << 20;

/// Where a hand-over's open reads: the shard, the commit register (its
/// bytes and generation) and, for a shard on node disks, its local copies.
pub(super) type HandedReads<'a, 'b> = (
    &'a ShardRef<'b>,
    Option<(Vec<u8>, u64)>,
    Option<&'a dyn BlobStore>,
);

/// A head another node handed to this process: the head read, the term it
/// was prepared at, and the standby restored then, when the head is at that
/// term plus one.
pub(in crate::writer) struct Transferred {
    pub(in crate::writer) head: ShardHead,
    prepared_term: i64,
    standby: Option<Standby>,
    /// The commit register (its bytes and generation) when the old holder's
    /// word named the standby's generation, so it is not read.
    pub(in crate::writer) register: Option<(Vec<u8>, u64)>,
    /// The node that asked to prepare it: the old holder.
    pub(in crate::writer) from: Option<String>,
}

impl HeadOpener {
    /// The head of a shard that slept here, when it still names this process
    /// at the term it slept at: one read, and no new term to take.
    pub(super) fn still_ours(
        &self,
        index: &IndexInfo,
        shard: u32,
        slept: Option<Slept>,
    ) -> Option<ShardHead> {
        let slept = slept?;
        let head = self.heads.read(&index.name, shard).ok().flatten()?;
        (head.term == slept.term
            && head.owner_node_id.as_deref() == Some(self.node_id.as_str())
            && head.owner_ephemeral_id.as_deref() == Some(self.ephemeral_id.as_str())
            && head.index_uuid.as_deref().is_none_or(|u| u == index.uuid))
        .then_some(head)
    }

    /// [`super::ShardOpener::open_handed`]: the head read first, then the
    /// shard admitted and opened only when it was handed here.
    pub(super) fn open_handed_here(
        &self,
        role: &WriterRole,
        index: &IndexInfo,
        shard: u32,
    ) -> Result<bool, OpenRefused> {
        match self.transferred(role, index, shard) {
            Some(handed) => self.admit_handed(role, index, shard, handed, true),
            None => Ok(false),
        }
    }

    /// [`super::ShardOpener::open_handed_as`] opens as
    /// [`Self::open_handed_here`], from the head the old holder wrote, and
    /// from the standby's commit when the register is at the standby's
    /// generation: no read before the restore.
    pub(super) fn open_handed_from(
        &self,
        role: &WriterRole,
        index: &IndexInfo,
        shard: u32,
        head: ShardHead,
        generation: Option<u64>,
    ) -> Result<bool, OpenRefused> {
        let Some(mut handed) = self.handed_as(role, index, shard, head) else {
            return Ok(false);
        };
        handed.register = handed
            .standby
            .as_mut()
            .filter(|s| generation == Some(s.generation))
            .map(|s| (std::mem::take(&mut s.manifest), s.generation));
        self.admit_handed(role, index, shard, handed, false)
    }

    /// Admits a shard known handed here and opens it. Unless `wait`, an
    /// admission under way elsewhere is not waited for: the shard is not
    /// opened, and its first write opens it.
    fn admit_handed(
        &self,
        role: &WriterRole,
        index: &IndexInfo,
        shard: u32,
        handed: Transferred,
        wait: bool,
    ) -> Result<bool, OpenRefused> {
        // Admitted only once the head is known handed here: a read never
        // makes room for a shard it then does not open.
        let admitting = &role.opening.admitting;
        let _admitting = match role.cap.get().filter(|c| c.max > 0) {
            None => None,
            Some(_) if wait => Some(lock(admitting)),
            Some(_) => match admitting.try_lock() {
                Ok(held) => Some(held),
                Err(std::sync::TryLockError::Poisoned(p)) => Some(p.into_inner()),
                Err(std::sync::TryLockError::WouldBlock) => return Ok(false),
            },
        };
        role.admit_open(index, shard)?;
        let opened = self.open_shard_with(role, index, shard, Some(handed));
        if opened.is_err() {
            // One try a prepare: a read does not repeat a failing open.
            role.forget_prepared(&index.uuid, shard);
        }
        opened.map(|()| true)
    }

    /// The head of a shard prepared here, when it names this process (node
    /// and ephemeral id) for this incarnation with no writers, at the
    /// prepared term plus one: one read, and only for a shard prepared here,
    /// so an open of any other shard reads nothing more. The standby comes
    /// with it when one is kept; a head at another term is taken as before.
    pub(super) fn transferred(
        &self,
        role: &WriterRole,
        index: &IndexInfo,
        shard: u32,
    ) -> Option<Transferred> {
        role.prepared(&index.uuid, shard)?;
        let head = self.heads.read(&index.name, shard).ok().flatten()?;
        self.handed_as(role, index, shard, head)
    }

    /// `head` as a shard handed here, when the shard was prepared here and
    /// `head` names this process for this incarnation with no writers at
    /// the prepared term plus one.
    fn handed_as(
        &self,
        role: &WriterRole,
        index: &IndexInfo,
        shard: u32,
        head: ShardHead,
    ) -> Option<Transferred> {
        let (prepared_term, _) = role.prepared(&index.uuid, shard)?;
        let ours = head.owner_node_id.as_deref() == Some(self.node_id.as_str())
            && head.owner_ephemeral_id.as_deref() == Some(self.ephemeral_id.as_str())
            && head.index_uuid.as_deref() == Some(index.uuid.as_str())
            && head.writers.is_empty()
            && head.term == prepared_term.saturating_add(1);
        if !ours {
            // Not handed here (yet): the prepare stays for a later open.
            return None;
        }
        let standby = role.take_standby(&index.uuid, shard);
        let from = role.prepared_from(&index.uuid, shard);
        Some(Transferred {
            head,
            prepared_term,
            standby,
            register: None,
            from,
        })
    }

    /// Opens a handed-over shard under its head's term from the register's
    /// commit `register` (its bytes and generation), adopting that
    /// generation: the files the standby holds are copied, the rest fetched,
    /// when the commit was written at the prepared term, builds on the
    /// standby's generation and adds at most [`WARM_FETCH_MAX_BYTES`];
    /// otherwise the whole commit is restored. With `local` (a shard on node
    /// disks, its commit kept there first) every file is read from those
    /// local copies alone, one read a run of touching files; without it from
    /// the bucket, large files in ranged parts several at once, as the
    /// node's `serverless.writer.restore.read_fanout` allows.
    ///
    /// # Errors
    ///
    /// The restore, the engine or the adoption failing; the shard is then
    /// not held.
    pub(super) fn open_transferred(
        &self,
        role: &WriterRole,
        (index, shard): (&IndexInfo, u32),
        transferred: Transferred,
        opening: Opening<'_>,
        (at, register, local): HandedReads<'_, '_>,
    ) -> Result<(), String> {
        let term = transferred.head.term;
        let Some((bytes, generation)) = register else {
            // No commit yet: the shard opens empty, as a first take does.
            role.note_transfer_open(false);
            return role
                .open_shard_from(index, shard, term, opening, |_| Ok(()), |_| Ok(None))
                .map(|_| ());
        };
        let plan = transferred.standby.as_ref().and_then(|standby| {
            plan(
                standby,
                (&bytes, generation),
                transferred.prepared_term,
                at,
                &self.base,
            )
        });
        role.note_transfer_open(plan.is_some());
        // ALLOC: one buffer a shard opened, buffer_bytes.
        let mut buf = vec![0u8; self.buffer_bytes];
        let adopt = Some((bytes.as_slice(), generation));
        let fanout = self.fanout.as_ref();
        let fill = |dir: &lucene_store::ByteBuffersDirectory| {
            match (&plan, &transferred.standby) {
                (Some((reuse, fetch)), Some(standby)) => {
                    for name in reuse {
                        // ALLOC: one file's bytes at a time, of a commit the
                        // standby's reservation bounds; until the open
                        // returns both copies are held, at most twice
                        // STANDBY_MAX_BYTES.
                        dir.copy_from(&standby.dir, name, name)
                            .map_err(|e| e.to_string())?;
                    }
                    match local {
                        // Local copies are read by runs, on this thread.
                        Some(local) => restore_files_as(local, fetch, dir, &mut buf, Reads::Runs),
                        None => {
                            restore_files_fanned(self.store.as_ref(), fetch, dir, &mut buf, fanout)
                        }
                    }
                }
                _ => match local {
                    Some(local) => restore_value_as(
                        local,
                        &self.base,
                        at,
                        (&bytes, generation),
                        dir,
                        &mut buf,
                        Reads::Runs,
                    ),
                    None => restore_value_fanned(
                        self.store.as_ref(),
                        &self.base,
                        at,
                        (&bytes, generation),
                        dir,
                        &mut buf,
                        fanout,
                    ),
                }
                .map(|_| ()),
            }
            .map_err(|e| e.to_string())
        };
        role.open_shard_adopting(index, shard, (term, adopt), opening, fill, |_| Ok(None))
            .map(|_| ())
    }
}

/// The files of the commit `register` to copy from `standby` (same name and
/// blob extent) and to fetch, when the commit is the standby's own
/// generation, or past it and written at `prepared_term`, and the fetched
/// files come to at most [`WARM_FETCH_MAX_BYTES`].
fn plan(
    standby: &Standby,
    (bytes, generation): (&[u8], u64),
    prepared_term: i64,
    at: &ShardRef<'_>,
    base: &str,
) -> Option<(Vec<String>, Vec<FileAt>)> {
    let manifest = CommitManifest::parse(bytes).ok()?;
    let builds_on = generation == standby.generation
        || generation > standby.generation && i64::try_from(manifest.term).ok()? == prepared_term;
    if !builds_on {
        return None;
    }
    // ALLOC: one name or file a file of the commit, at most manifest::MAX_FILES.
    let (mut reuse, mut fetch) = (Vec::new(), Vec::new());
    // ALLOC: one entry a file of the standby, at most manifest::MAX_FILES.
    let held: HashSet<(&str, &str, u64, u64)> = standby
        .extents
        .iter()
        .map(|e| (e.name.as_str(), e.key.as_str(), e.offset, e.length))
        .collect();
    let mut fetched = 0u64;
    for file in at.resolve(base, &manifest).ok()? {
        let length = file.length?;
        let held = held.contains(&(file.name.as_ref(), file.key.as_str(), file.offset, length));
        if held {
            reuse.push(file.name.into_owned());
        } else {
            fetched = fetched.saturating_add(length);
            fetch.push(FileAt {
                name: file.name.into_owned(),
                key: file.key,
                offset: file.offset,
                length,
            });
        }
    }
    (fetched <= WARM_FETCH_MAX_BYTES).then_some((reuse, fetch))
}

#[cfg(test)]
mod tests;
