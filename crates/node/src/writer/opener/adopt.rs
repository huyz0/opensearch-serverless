//! Heads this process holds without having taken them: a shard that slept
//! here, and a shard another node handed to this one. Each is opened from
//! one head read and no swap, so this process never takes its own head and
//! names itself among the writers, which would fence its own live log.
//! Docs: docs/specs/placement-warm-move.

use std::collections::HashSet;

use lucene_store::Directory;

use oss_format::{CommitManifest, ShardHead, ShardRef};
use oss_writer::bulk::IndexInfo;
use oss_writer::takeover::{FileAt, restore_files, restore_value};

use super::super::hibernate::Slept;
use super::super::prepare::standby::Standby;
use super::super::takeover::Opening;
use super::super::{OpenRefused, lock};
use super::{HeadOpener, WriterRole};

/// The most bytes a hand-over's open fetches beyond its standby; past it the
/// shard opens from the whole commit.
pub const WARM_FETCH_MAX_BYTES: u64 = 64 << 20;

/// A head another node handed to this process: the head read, the term it
/// was prepared at, and the standby restored then, when the head is at that
/// term plus one.
pub(in crate::writer) struct Transferred {
    pub(in crate::writer) head: ShardHead,
    prepared_term: i64,
    standby: Option<Standby>,
}

impl HeadOpener {
    /// [`super::ShardOpener::hand_over`]: one head transfer from this
    /// process to `to`.
    pub(super) fn transfer_head(
        &self,
        (index, uuid, shard): (&str, &str, u32),
        term: i64,
        to: (&str, &str),
    ) -> Option<bool> {
        let from = (self.node_id.as_str(), self.ephemeral_id.as_str());
        match self.heads.transfer(index, shard, from, term, uuid, to) {
            Ok(Some(_)) => Some(true),
            Ok(None) => None,
            Err(_) => Some(false),
        }
    }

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
        let Some(handed) = self.transferred(role, index, shard) else {
            return Ok(false);
        };
        // Admitted only once the head is known handed here: a read never
        // makes room for a shard it then does not open.
        let _admitting = role
            .cap
            .get()
            .filter(|c| c.max > 0)
            .map(|_| lock(&role.opening.admitting));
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
        let (prepared_term, _) = role.prepared(&index.uuid, shard)?;
        let head = self.heads.read(&index.name, shard).ok().flatten()?;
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
        Some(Transferred {
            head,
            prepared_term,
            standby,
        })
    }

    /// Opens a handed-over shard under its head's term from the register's
    /// commit `register` (its bytes and generation), adopting that
    /// generation: the files the standby holds are copied, the rest fetched,
    /// when the commit was written at the prepared term, builds on the
    /// standby's generation and adds at most [`WARM_FETCH_MAX_BYTES`];
    /// otherwise the whole commit is restored.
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
        (at, register): (&ShardRef<'_>, Option<(Vec<u8>, u64)>),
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
        let store = self.store.as_ref();
        let adopt = Some((bytes.as_slice(), generation));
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
                    restore_files(store, fetch, dir, &mut buf)
                }
                _ => restore_value(store, &self.base, at, &bytes, generation, dir, &mut buf)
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
