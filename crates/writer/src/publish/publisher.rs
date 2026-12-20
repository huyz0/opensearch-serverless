//! `ShardPublisher`: a shard's commit, file by file, into its segment blobs
//! and its register.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use lucene_store::Directory;
use oss_blob::copy::RangeSource;
use oss_blob::{BlobStore, SwapOutcome};
use oss_format::{ManifestEntry, ShardRef, encode_manifest_with_docs};

use super::PublishError;
use super::commit_register::{CommitRegister, OwnRegister};
use super::gate::GateCommit;
use super::own_files::OwnFiles;
use super::packed::{PackPlacement, expired};
use super::register::{Known, Last, fence};
use super::staging::{Staged, due};
use crate::boot_clock::BootInstant;
use crate::bulk::IdGenerator;
use crate::pack::SWAP_DEADLINE_MILLIS;

/// What a publish did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Published {
    /// The manifest as the register holds it, for readers that are pushed
    /// the commit.
    pub manifest: Vec<u8>,
    /// The register's generation after the publish.
    pub generation: u64,
    /// Blobs this publish created, by name in the term container.
    pub blobs: Vec<String>,
    /// Whether another publish of this writer's own got there first, so the
    /// manifest is its, not this one's.
    pub superseded: bool,
    /// Whether the manifest is staged, not in the register: the generation
    /// is then the register's, which this commit did not move.
    pub staged: bool,
}

/// One shard's publisher. Callers serialise its publishes.
pub struct ShardPublisher {
    pub(super) store: Arc<dyn BlobStore>,
    pub(super) base: String,
    pub(super) register: Arc<dyn CommitRegister>,
    pub(super) ids: IdGenerator,
    pub(super) last: Option<Last>,
    pub(super) packs: Option<PackPlacement>,
    pub(super) swap_deadline: Duration,
    /// The checkpoint age when staging is on.
    pub(super) staging: Option<Duration>,
    pub(super) staged: Option<Staged>,
    pub(super) sequence: i64,
    /// When the oldest pack of a commit adopted from a predecessor's log
    /// landed, minus the open margin: the commit is only that old to a swap.
    pub(super) adopted: Option<BootInstant>,
    /// The pruning digest of the commit the next publish uploads, given by
    /// [`Self::set_digest`]; taken by that publish, so a publish nobody gave
    /// one to writes none.
    pub(super) digest: Option<oss_format::PruningDigest>,
    pub(super) docs: Option<u64>,
    /// A commit adopted for a hand-over: until one swap lands, no publish
    /// reads the register to build on, so a register that moved is never
    /// overwritten.
    pub(super) strict: bool,
    /// The copy gate every swap asks first, when the node gave one.
    pub(super) gate: Option<Arc<dyn super::gate::CopyGate>>,
}

impl std::fmt::Debug for ShardPublisher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShardPublisher")
            .field("base", &self.base)
            .field("remembered", &self.last.is_some())
            .finish_non_exhaustive()
    }
}

impl ShardPublisher {
    /// A publisher of `shard` under the cluster's `base` (empty, or ending in
    /// `/`).
    ///
    /// # Errors
    ///
    /// [`PublishError::Format`] when the index name, uuid or base cannot be
    /// part of a key.
    pub fn new(
        store: Arc<dyn BlobStore>,
        base: &str,
        shard: &ShardRef<'_>,
    ) -> Result<Self, PublishError> {
        let register = OwnRegister::new(Arc::clone(&store), shard.manifest_key(base)?);
        Ok(Self {
            store,
            base: shard.base_path(base)?,
            // ALLOC: one register a publisher.
            register: Arc::new(register),
            ids: IdGenerator::random(),
            last: None,
            packs: None,
            swap_deadline: Duration::from_millis(SWAP_DEADLINE_MILLIS),
            staging: None,
            staged: None,
            sequence: -1,
            adopted: None,
            strict: false,
            digest: None,
            docs: None,
            gate: None,
        })
    }

    /// The register generation this publisher last wrote, when it
    /// remembers one: the register's own while no one else writes it. A
    /// swap whose answer was lost leaves none.
    #[must_use]
    pub fn last_generation(&self) -> Option<u64> {
        self.last.as_ref().map(|l| l.generation)
    }

    /// Records this shard's commits somewhere other than its own manifest
    /// register: a bucket member's entry in its bucket's manifest. Set before
    /// the first publish.
    pub fn commit_register(&mut self, register: Arc<dyn CommitRegister>) {
        self.register = register;
        self.last = None;
    }

    /// Sends this shard's next publishes' small segment blobs to node packs
    /// (`Some`) or to blobs of their own (`None`, the default), per publish.
    pub fn use_packs(&mut self, placement: Option<PackPlacement>) {
        self.packs = placement;
    }

    /// How long a publish may take from its pack landing to its manifest
    /// swap; [`SWAP_DEADLINE_MILLIS`] unless a test shortens it.
    pub fn set_swap_deadline(&mut self, deadline: Duration) {
        self.swap_deadline = deadline;
    }

    /// Gives the next publish its commit's pruning digest: exact, or wider.
    pub fn set_digest(&mut self, digest: Option<oss_format::PruningDigest>) {
        self.digest = digest;
    }

    /// Gives the next publish its commit's live document count (ADR 0111).
    pub fn set_docs(&mut self, docs: Option<u64>) {
        self.docs = docs;
    }

    /// Publishes the commit whose files are `files` in `dir`, as `writer` of
    /// `term`, `wal_ordinal` being how far into the node log it reaches
    /// (negative for unknown); `now_millis` names a blob whose plain name is
    /// taken.
    ///
    /// Only the files the last published commit does not already name are
    /// uploaded, a segment's new files as one blob, and the manifest is
    /// swapped in over the generation this publisher last wrote.
    ///
    /// # Errors
    ///
    /// [`PublishError::Stale`] when a newer term holds the register,
    /// [`PublishError::Foreign`] when another writer holds this term,
    /// [`PublishError::CopiesShort`] (the commit is kept for the next try) or
    /// [`PublishError::CopiesStale`] from the copy gate, and the store's, the
    /// format's or the directory's failures.
    pub fn publish(
        &mut self,
        dir: &dyn Directory,
        files: &[String],
        term: u64,
        writer: &str,
        wal_ordinal: i64,
        now_millis: u64,
    ) -> Result<Published, PublishError> {
        self.publish_with(
            dir,
            files,
            term,
            Some(writer),
            wal_ordinal,
            now_millis,
            false,
        )
    }

    /// [`Self::publish`] for a routine publish: with staging on, it keeps the
    /// manifest instead of swapping the register while the publisher holds
    /// the register it last wrote in this term as `writer` and the oldest
    /// staged commit is younger than the checkpoint age.
    ///
    /// # Errors
    ///
    /// As [`Self::publish`].
    pub fn publish_routine(
        &mut self,
        dir: &dyn Directory,
        files: &[String],
        term: u64,
        writer: &str,
        wal_ordinal: i64,
        now_millis: u64,
    ) -> Result<Published, PublishError> {
        self.publish_with(
            dir,
            files,
            term,
            Some(writer),
            wal_ordinal,
            now_millis,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn publish_with(
        &mut self,
        dir: &dyn Directory,
        files: &[String],
        term: u64,
        writer: Option<&str>,
        wal_ordinal: i64,
        now_millis: u64,
        routine: bool,
    ) -> Result<Published, PublishError> {
        let adopting = self.adopted.is_some();
        let done = self.publish_once(dir, files, term, writer, wal_ordinal, now_millis, routine);
        if adopting
            && done
                .as_ref()
                .is_err_and(|e| !matches!(e, PublishError::CopiesShort))
        {
            // The commit adopted from a log was this publish's only chance: a
            // later one builds on the register.
            // A commit kept short rests on it too.
            self.adopted = None;
            self.last = None;
            self.staged = None;
        }
        done
    }

    #[allow(clippy::too_many_arguments)]
    fn publish_once(
        &mut self,
        dir: &dyn Directory,
        files: &[String],
        term: u64,
        writer: Option<&str>,
        wal_ordinal: i64,
        now_millis: u64,
        routine: bool,
    ) -> Result<Published, PublishError> {
        // Taken first, so an early return still spends them.
        let (digest, docs) = (self.digest.take(), self.docs.take());
        if self.adoption_lost() {
            return Err(PublishError::AdoptionLost);
        }
        // A staged commit whose packs may be judged unreferenced is dropped:
        // its files are uploaded again.
        if self
            .staged
            .as_ref()
            .is_some_and(|s| expired(s.oldest.elapsed(), self.swap_deadline))
        {
            self.staged = None;
        }
        // An adopted commit's one chance: it is spent by this publish, and a
        // swap lost over it is not retried over what the register holds now.
        let adopted = self.adopted.take();
        // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
        let mut uploaded: BTreeMap<String, Known> = BTreeMap::new();
        // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
        let mut blobs: Vec<String> = Vec::new();
        // When this publish asked for its pack, the earliest, so the swap's
        // age check never undercounts how long ago a pack landed.
        let mut packed_at: Option<BootInstant> = None;
        // A gate keeping the node's own copy reads it from the directory,
        // which a staged commit's flush does not have: its shard never stages.
        let staging = self.staging.filter(|_| !self.gate_keeps_own());
        // At most two rounds: a swap lost over a remembered generation is
        // tried once more over what the register holds.
        for round in 0..2 {
            let remembered = self.last.is_some();
            // A publish that cannot stage swaps: it reads and uploads
            // nothing the gate cannot confirm.
            if writer.is_some()
                && !(routine && remembered && staging.is_some())
                && !self.gate_ready()
            {
                self.adopted = adopted;
                return Err(PublishError::CopiesShort);
            }
            let (base, generation) = match self.last.clone() {
                Some(last) => (last, None),
                None => {
                    let read = self.read_register()?;
                    (read.0, Some(read.1))
                }
            };
            fence(&base, term, writer)?;
            // A publisher made again in a term continues what the register holds.
            self.sequence = self.sequence.max(base.stage_seq);
            let generation = generation.unwrap_or(base.generation);
            let stage_now = routine
                && remembered
                && base.term == term
                && base.writer.as_deref() == writer
                && staging.is_some_and(|age| {
                    !due(
                        self.staged
                            .as_ref()
                            .map_or(Duration::ZERO, |s| s.oldest.elapsed()),
                        age,
                    )
                });
            // Nor does one that could have staged but swaps.
            if writer.is_some() && !stage_now && !self.gate_ready() {
                self.adopted = adopted;
                return Err(PublishError::CopiesShort);
            }
            let mut known = base.files.clone();
            if let Some(staged) = &self.staged {
                known.extend(staged.files.iter().map(|(k, v)| (k.clone(), v.clone())));
            }
            known.extend(uploaded.iter().map(|(k, v)| (k.clone(), v.clone())));
            let entries = self.upload(
                dir,
                files,
                term,
                &known,
                &mut uploaded,
                &mut blobs,
                &mut packed_at,
                now_millis,
            )?;
            let refs: Vec<ManifestEntry<'_>> = entries
                .iter()
                .map(|(name, known)| ManifestEntry {
                    name,
                    location: known.location.clone(),
                    length: known.length,
                })
                // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
                .collect();
            let stage_sequence = if self.staging.is_some() {
                self.sequence = self.sequence.saturating_add(1);
                self.sequence
            } else {
                -1
            };
            let manifest = encode_manifest_with_docs(
                term,
                writer,
                &refs,
                wal_ordinal,
                stage_sequence,
                digest.as_ref(),
                docs,
            )?;
            // Collection deletes a pack no manifest names once it is old
            // enough; a swap this late could name one already gone.
            if packed_at
                .into_iter()
                .chain(adopted)
                .any(|at| expired(at.elapsed(), self.swap_deadline))
            {
                self.last = None;
                return Err(PublishError::PackExpired);
            }
            if stage_now {
                let oldest = self
                    .staged
                    .as_ref()
                    .map_or_else(BootInstant::now, |s| s.oldest)
                    .min(packed_at.unwrap_or_else(BootInstant::now));
                // ALLOC: one manifest's bytes and names a shard with a staged commit.
                self.staged = Some(Staged {
                    manifest: manifest.clone(),
                    files: entries,
                    term,
                    // ALLOC: one name a shard with a staged commit.
                    writer: writer.unwrap_or_default().to_owned(),
                    oldest,
                });
                return Ok(Published {
                    manifest,
                    generation,
                    blobs,
                    superseded: false,
                    staged: true,
                });
            }
            // A gate keeping the node's own copy reads the files the
            // register does not hold yet from the directory: no GET.
            let own = self.gate.is_some().then(|| {
                let fresh = entries
                    .iter()
                    .filter(|(name, _)| !base.files.contains_key(*name));
                let fresh = fresh.map(|(n, k)| (n.as_str(), k.location.as_str(), k.length));
                OwnFiles::new(dir, &self.base, fresh)
            });
            let commit = GateCommit {
                term,
                generation,
                entries: &refs,
                source: own.as_ref().map(|own| own as &dyn RangeSource),
                claim: false,
            };
            // Every pack the manifest names: this publish's, an adopted
            // commit's, and a staged or short commit's whose files it reuses.
            let oldest = packed_at
                .into_iter()
                .chain(adopted)
                .chain(self.staged.as_ref().map(|s| s.oldest))
                .min();
            // A commit with no writer (a split's build commit) is never
            // visible to readers, so it asks no one.
            let swapped = self.swap_commit(&commit, &manifest, oldest, writer.is_some());
            let (swapped, named) = match swapped {
                Ok((outcome, named)) => (Ok(outcome), named),
                Err(e) => (Err(e), None),
            };
            match swapped {
                Err(PublishError::CopiesShort) => {
                    // Nothing was swapped: the register is still at the
                    // generation asked over, and the commit waits for the
                    // next try.
                    self.adopted = adopted;
                    if self.last.is_none() {
                        self.last = Some(base);
                    }
                    self.keep_short(Staged {
                        manifest,
                        files: entries,
                        term,
                        // ALLOC: one name a shard with a short commit.
                        writer: writer.unwrap_or_default().to_owned(),
                        oldest: oldest.unwrap_or_else(BootInstant::now),
                    });
                    return Err(PublishError::CopiesShort);
                }
                // A swap whose answer was lost may have landed: the register's
                // generation is then unknown, and the next publish reads it.
                Err(e) => {
                    self.last = None;
                    if adopted.is_some() && matches!(e, PublishError::CopiesStale) {
                        // As a lost swap over an adopted commit: the register
                        // moved past it, and nothing is built over the move.
                        return Err(PublishError::AdoptionLost);
                    }
                    return Err(e);
                }
                Ok(SwapOutcome::Applied(now)) => {
                    self.staged = None;
                    self.strict = false;
                    self.last = Some(Last {
                        generation: now,
                        term,
                        // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
                        writer: writer.map(str::to_owned),
                        files: entries,
                        stage_seq: stage_sequence,
                    });
                    return Ok(Published {
                        manifest: named.unwrap_or(manifest),
                        generation: now,
                        blobs,
                        superseded: false,
                        staged: false,
                    });
                }
                Ok(SwapOutcome::Conflict(_)) => {
                    self.last = None;
                    self.staged = None;
                    if adopted.is_some() || self.strict {
                        return Err(PublishError::AdoptionLost);
                    }
                    if remembered && round == 0 {
                        // The register moved under what this publisher
                        // remembered: read it and publish over it, once.
                        continue;
                    }
                    return self.after_lost_swap(term, writer, blobs);
                }
            }
        }
        Err(PublishError::Stale { term, found: None })
    }
}
