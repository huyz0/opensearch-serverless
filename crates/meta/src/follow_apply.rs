//! One step of following a leader shard from another cluster's store (ADR
//! 0085, replication slice 6a): make the follower shard's published commit
//! name the leader's files.
//!
//! The leader shard's commit register is read through a read-only view of
//! its store, so nothing of the leader is ever written. When the follower's
//! manifest names the same files at the same lengths, the step writes
//! nothing. Otherwise every leader file the follower manifest does not name
//! at that length is created whole, only if absent, in term container
//! `t=W`, where W is one past the follower manifest's term, each checked
//! against its Lucene footer's CRC as it streams. Then the follower manifest
//! is swapped, by compare-and-swap from the generation read, to term W
//! naming the kept files where they were and the copied ones in `t=W`.
//!
//! Why `t=W`: the follower's janitor deletes an unnamed blob only in a term
//! container older than its manifest's term, so files copied above that
//! term are never taken while the copy runs, and two followers racing on
//! one shard write the same keys with the same bytes (a file's name never
//! names other bytes) while only one swap lands; a key already taken at
//! another length is refused, never named. The caller reports the landed
//! term and files as published, so the files a later commit drops are
//! reclaimed by the janitor's usual sweep, and the steps that lost a race
//! leave blobs in the live term only until the next one lands.
//!
//! A file is kept, and a step is a no-op, on name and length alone, which
//! holds only for files this follow copied from this leader: a follower
//! manifest a writer published (it names one) keeps nothing, and a follow
//! re-pointed at a leader recreated under a new uuid starts its follower
//! over. The follower has no writer while it follows (its write block):
//! since each landed step raises the manifest's term, whatever ends the
//! follow raises the shard head's term to at least the manifest's before
//! a writer may take it, or that writer's publishes are refused as stale.
//! Each raised term also makes the janitor list the shard once on its next
//! sweep (a new term), so a followed shard costs one LIST per landed step
//! on top of the copy (stated in `docs/specs/replication`, slice 6a).
//!
//! A leader that is a member of a shared bucket has no shard register: its
//! commit is its entry in the bucket's manifest, read in its place.
//!
//! Cost per step: one register read of the leader and one of the follower;
//! when the files changed, one create and one ranged GET a buffer for each
//! file copied, and one register swap (or create). No LIST: every key and
//! length is in the two commits.

use std::sync::Arc;

use oss_blob::state::{BlobState, StateStore};
use oss_blob::{BlobStore, CreateOutcome, ReadOnlyStore, SwapOutcome};
use oss_format::{
    CommitManifest, FileLocation, ManifestEntry, ShardRef, StockFileCheck, bucket_manifest_key,
    encode_manifest_with_docs,
};

use crate::copy_checked::{Checked, Files, files_of};
use crate::ranged_source::{RangedSource, StoreRanges};
use crate::snapshot_restore::{CopyBuffers, RestoreError};

/// A shard of one index: its name, uuid and number.
pub type ShardAt<'a> = (&'a str, &'a str, u32);

/// What one step did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Followed {
    /// The leader shard has never published: there is nothing to follow.
    NoCommit,
    /// The follower has no manifest, and the step was not to make a first
    /// one: the follower is gone, or was never copied.
    NoFollower,
    /// The follower already names the leader's files; nothing was written.
    Unchanged {
        /// The follower manifest's term.
        term: u64,
    },
    /// The follower manifest now names the leader's files.
    Landed {
        /// The term the manifest landed at, and the container copies went to.
        term: u64,
        /// Files copied.
        files: u64,
        /// Bytes copied.
        bytes: u64,
        /// Every file the landed manifest names, in name order.
        names: Vec<String>,
        /// The manifest landed, as its register holds it: what a reader of
        /// the follower is told to open.
        manifest: Vec<u8>,
    },
}

/// What a step saw of one shard, for the next step of it: a digest of the
/// leader commit's bytes, and the follower manifest's generation and term.
/// A step whose leader commit is the one seen, with the follower seen,
/// reads nothing more: the follower still names that commit's files,
/// unless a stop moved it, which no step lands over. The commit, not its
/// register's generation, is compared: a shared bucket's register moves
/// on every member's publish.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    /// The first 128 bits of the SHA-256 of the leader commit's bytes.
    pub leader: Option<[u8; 16]>,
    /// The follower manifest's generation and term.
    pub follower: Option<(u64, u64)>,
    /// The generation of the leader register the commit was read from: a
    /// leader bucket's manifest for a bucket member, so a later answer
    /// from an older read of it can be told apart.
    pub generation: Option<u64>,
}

impl Seen {
    /// Whether a step from leader commit `commit` would read nothing more:
    /// the follower was seen and the commit is the one it names.
    #[must_use]
    pub fn unchanged(&self, commit: &[u8]) -> bool {
        self.follower.is_some() && self.leader == Some(crate::follow_bucket::digest(commit))
    }
}

/// Copies leader shards from another deployment's store into this one.
pub struct FollowCopy {
    /// Writes of the follower's files.
    store: Arc<dyn BlobStore>,
    /// The follower's commit registers.
    state: Arc<dyn StateStore>,
    /// Reads of the leader, its registers included, refusing any write.
    leader: Arc<dyn BlobStore>,
    leader_state: Arc<dyn StateStore>,
    leader_base: String,
    /// The shared bucket the leader index is a member of: its commit is
    /// its entry in the bucket's manifest, not a shard register.
    leader_bucket: Option<String>,
    base: String,
}

impl FollowCopy {
    /// A copy from the leader's `leader_store` under `leader_base` into
    /// `store` under `base`; registers in each store's own.
    #[must_use]
    pub fn new(
        leader_store: Arc<dyn BlobStore>,
        leader_base: &str,
        store: Arc<dyn BlobStore>,
        base: &str,
    ) -> Self {
        // ALLOC: two adapters and a view, once a follower.
        let leader: Arc<dyn BlobStore> = Arc::new(ReadOnlyStore::new(leader_store));
        Self {
            state: Arc::new(BlobState::new(Arc::clone(&store))),
            leader_state: Arc::new(BlobState::new(Arc::clone(&leader))),
            leader,
            store,
            // ALLOC: two base paths a follower.
            leader_base: leader_base.to_owned(),
            leader_bucket: None,
            base: base.to_owned(),
        }
    }

    /// This copy, of a leader that is a member of the shared `bucket`, or
    /// of one with shard registers of its own for `None`.
    #[must_use]
    pub fn with_leader_bucket(mut self, bucket: Option<&str>) -> Self {
        // ALLOC: one bucket id a follower.
        self.leader_bucket = bucket.map(str::to_owned);
        self
    }

    /// The leader shard's published commit, from its shard register or its
    /// bucket's manifest: one register read either way. `None` when it has
    /// published nothing.
    fn leader_commit(
        &self,
        from: &ShardRef<'_>,
        buf: &mut [u8],
    ) -> Result<Option<(Vec<u8>, u64)>, RestoreError> {
        let Some(bucket) = &self.leader_bucket else {
            return read(
                self.leader_state.as_ref(),
                &from.manifest_key(&self.leader_base)?,
                buf,
            );
        };
        crate::follow_bucket::one_shard(from.shard)?;
        let key = bucket_manifest_key(&self.leader_base, bucket)?;
        // No manifest yet: the bucket has published nothing, as a
        // member's commit bytes read it.
        let Some(read) = self.leader_state.read(&key, buf)? else {
            return Ok(None);
        };
        crate::follow_bucket::member_commit(
            buf.get(..read.len).unwrap_or_default(),
            (bucket, from.uuid),
            read.generation,
        )
    }

    /// The leader's base, as its keys are under.
    pub(crate) fn leader_base(&self) -> &str {
        &self.leader_base
    }

    /// The leader's bucket, for a member.
    pub(crate) fn leader_bucket(&self) -> Option<&str> {
        self.leader_bucket.as_deref()
    }

    /// The leader's registers, read only.
    pub(crate) fn leader_state(&self) -> &dyn StateStore {
        self.leader_state.as_ref()
    }

    /// This copy, the follower's registers in `state`. The leader's stay
    /// in its object store, read through the read-only view.
    #[must_use]
    pub fn with_state(mut self, state: Arc<dyn StateStore>) -> Self {
        self.state = state;
        self
    }

    /// Makes `follower`'s manifest name the files of `leader`'s published
    /// commit. `record_buf` holds one register value; `cancel` is asked
    /// before each file copied, and `may_land` after the follower manifest
    /// was read and every file copied, just before the swap: a stop that
    /// moves the manifest after its record says stopped then either makes
    /// the swap conflict or is seen by `may_land`, so no step lands after
    /// it. A first manifest, which a stop cannot move, is asked about once
    /// more after its create and deleted at its generation on a no.
    ///
    /// # Errors
    ///
    /// [`RestoreError::Conflict`] when another step swapped the follower
    /// manifest first (its files are the same bytes: read again and the
    /// work is done or smaller); [`RestoreError::Unsupported`] for a leader
    /// file only node disks hold or with no length;
    /// [`RestoreError::Cancelled`], also when `may_land` says no; the store's error, `NotFound` for a
    /// leader file the leader retired since its commit was read, and a file
    /// that fails its footer check.
    pub fn follow_shard(
        &self,
        leader: ShardAt<'_>,
        follower: ShardAt<'_>,
        record_buf: &mut [u8],
        buffers: &mut CopyBuffers<'_>,
        cancel: &dyn Fn() -> bool,
        may_land: &dyn Fn() -> bool,
    ) -> Result<Followed, RestoreError> {
        let mut seen = Seen::default();
        self.follow_shard_seen(
            (leader, follower),
            record_buf,
            buffers,
            (cancel, may_land),
            &mut seen,
            true,
        )
    }

    /// [`Self::follow_shard`], remembering in `seen` what it read for the
    /// shard's next step: a step whose leader commit is the generation
    /// `seen` names, with the follower seen, costs that one read and is
    /// [`Followed::Unchanged`]. With `may_create` false a follower with no
    /// manifest is [`Followed::NoFollower`] and nothing is copied: a
    /// follow past its first copy never makes a follower that is gone.
    /// `seen` is cleared on an error, so the next step reads both.
    ///
    /// # Errors
    ///
    /// As [`Self::follow_shard`].
    pub fn follow_shard_seen(
        &self,
        (leader, follower): (ShardAt<'_>, ShardAt<'_>),
        record_buf: &mut [u8],
        buffers: &mut CopyBuffers<'_>,
        (cancel, may_land): (&dyn Fn() -> bool, &dyn Fn() -> bool),
        seen: &mut Seen,
        may_create: bool,
    ) -> Result<Followed, RestoreError> {
        self.step_seen(
            (leader, follower),
            None,
            record_buf,
            buffers,
            (cancel, may_land),
            seen,
            may_create,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn step(
        &self,
        (leader, follower): (ShardAt<'_>, ShardAt<'_>),
        given: Option<Option<(Vec<u8>, u64)>>,
        record_buf: &mut [u8],
        buffers: &mut CopyBuffers<'_>,
        (cancel, may_land): (&dyn Fn() -> bool, &dyn Fn() -> bool),
        (held_seen, seen): (Seen, &mut Seen),
        may_create: bool,
    ) -> Result<Followed, RestoreError> {
        let from = ShardRef {
            index: leader.0,
            uuid: leader.1,
            shard: leader.2,
        };
        let to = ShardRef {
            index: follower.0,
            uuid: follower.1,
            shard: follower.2,
        };
        let commit = match given {
            Some(given) => given,
            None => self.leader_commit(&from, record_buf)?,
        };
        let Some((lead, read_at)) = commit else {
            // Stepped from no commit: no read generation to remember.
            seen.generation = None;
            return Ok(Followed::NoCommit);
        };
        let lead_digest = crate::follow_bucket::digest(&lead);
        if let (Some(seen_lead), Some((at, term))) = (held_seen.leader, held_seen.follower)
            && seen_lead == lead_digest
        {
            *seen = Seen {
                leader: Some(lead_digest),
                follower: Some((at, term)),
                generation: Some(read_at),
            };
            return Ok(Followed::Unchanged { term });
        }
        let lead_commit = CommitManifest::parse(&lead)?;
        let lead_files = files_of(&lead_commit)?;
        let to_key = to.manifest_key(&self.base)?;
        let (generation, term, held) = match self.state.read(&to_key, record_buf)? {
            None if !may_create => return Ok(Followed::NoFollower),
            Some(read) => {
                let value = record_buf.get(..read.len).unwrap_or_default();
                let commit = CommitManifest::parse(value)?;
                // A writer's commit is not a copy of this leader: keep none of it.
                let held = if commit.writer.is_some() {
                    Files::new()
                } else {
                    files_of(&commit)?
                };
                (Some(read.generation), commit.term, held)
            }
            None => (None, 0, Files::new()),
        };
        if let Some(at) = generation
            && same_files(&lead_files, &held)
        {
            *seen = Seen {
                leader: Some(lead_digest),
                follower: Some((at, term)),
                generation: Some(read_at),
            };
            return Ok(Followed::Unchanged { term });
        }
        let term = term.checked_add(1).ok_or(RestoreError::Unsupported(
            "the follower manifest's term is at its bound",
        ))?;
        // ALLOC: one term container name a step.
        let term_dir = format!("t={term}");
        let copied = FileLocation::Whole {
            term_dir: &term_dir,
        };
        let copied_at = copied.encode();
        let (mut files, mut bytes) = (0u64, 0u64);
        // ALLOC: one entry a leader file, at most the manifest's file bound.
        let mut entries = Vec::with_capacity(lead_files.len());
        for (name, (location, length)) in &lead_files {
            if let Some((kept, _)) = held.get(name).filter(|(_, n)| n == length) {
                entries.push(ManifestEntry {
                    name,
                    location: kept.clone(), // ALLOC: one location a kept file.
                    length: *length,
                });
                continue;
            }
            if cancel() {
                return Err(RestoreError::Cancelled);
            }
            // ALLOC: two keys a file copied, the length of their parts.
            let (key, offset) =
                from.blob_key(&self.leader_base, name, &FileLocation::parse(location)?)?;
            // ALLOC: as above.
            let (dest, _) = to.blob_key(&self.base, name, &copied)?;
            let mut body = Checked {
                check: StockFileCheck::measured(*length, 0)?,
                inner: RangedSource {
                    store: &StoreRanges(self.leader.as_ref()),
                    key: &key,
                    start: offset,
                    length: *length,
                    done: 0,
                    scratch: &mut *buffers.read,
                },
            };
            match self
                .store
                .create_if_absent(&dest, &mut body, &mut *buffers.write)?
            {
                CreateOutcome::Created => {
                    files = files.saturating_add(1);
                    bytes = bytes.saturating_add(*length);
                }
                // Taken: the same file by a racing or an earlier step, unless
                // its length says otherwise (one HEAD, on this path only).
                CreateOutcome::AlreadyExists => {
                    if self.store.head(&dest)?.map(|m| m.len) != Some(*length) {
                        return Err(RestoreError::Unsupported(
                            "a follower key holds another file at another length",
                        ));
                    }
                }
            }
            entries.push(ManifestEntry {
                name,
                location: copied_at.clone(), // ALLOC: one location a file copied.
                length: *length,
            });
        }
        let docs = u64::try_from(lead_commit.docs).ok();
        let value = encode_manifest_with_docs(
            term,
            None,
            &entries,
            -1,
            -1,
            lead_commit.digest.as_ref(),
            docs,
        )?;
        if !may_land() {
            return Err(RestoreError::Cancelled);
        }
        let outcome = match generation {
            Some(generation) => self.state.swap(&to_key, generation, &value)?,
            None => self.state.create(&to_key, &value)?,
        };
        let landed = match outcome {
            SwapOutcome::Applied(landed) => landed,
            SwapOutcome::Conflict(_) => return Err(RestoreError::Conflict { shard: follower.2 }),
        };
        // A stop finds no manifest to move while a first one is created, so
        // the create is asked about again, and taken back, from the
        // generation it made, when the follow ended meanwhile: a writer that
        // took the shard since has moved it and keeps it.
        if generation.is_none() && !may_land() {
            self.state.delete(&to_key, landed)?;
            return Err(RestoreError::Cancelled);
        }
        *seen = Seen {
            leader: Some(lead_digest),
            follower: Some((landed, term)),
            generation: Some(read_at),
        };
        // ALLOC: one name a landed file, at most the manifest's file bound.
        let mut names: Vec<String> = lead_files.into_keys().collect();
        names.sort_unstable();
        Ok(Followed::Landed {
            term,
            files,
            bytes,
            names,
            manifest: value,
        })
    }
}

/// Whether two commits name the same files at the same lengths: a Lucene
/// file name never names other bytes, so they are the same commit.
fn same_files(lead: &Files, held: &Files) -> bool {
    lead.len() == held.len()
        && lead
            .iter()
            .all(|(name, (_, length))| held.get(name).is_some_and(|(_, n)| n == length))
}

/// A register's value, or `None` when there is none. Cost: one read.
fn read(
    state: &dyn StateStore,
    key: &str,
    buf: &mut [u8],
) -> Result<Option<(Vec<u8>, u64)>, RestoreError> {
    let Some(read) = state.read(key, buf)? else {
        return Ok(None);
    };
    // ALLOC: one register value a step, at most the caller's record buffer.
    Ok(Some((
        buf.get(..read.len).unwrap_or_default().to_vec(),
        read.generation,
    )))
}

#[cfg(test)]
#[path = "follow_apply_tests.rs"]
mod tests;
