//! Copying a hybrid index's shards from the stock members' base into this
//! cluster's own, for releasing the index from the stock cluster (ADR 0218
//! section 9; spec `docs/specs/unlisted-indices`, AC-20).
//!
//! The index keeps its name and uuid. Each shard's published commit is read
//! from its register under the stock base, through a read-only view of the
//! store, so nothing under that base is ever written. Every file the commit
//! lists is created whole in the first-term container under this cluster's
//! base, only if absent (a file's name never names other bytes, so a key
//! already there is the same file), each checked against its Lucene
//! footer's CRC as it streams. The register is read again: while the
//! commit's files changed (a merge on the member published), the files the
//! new commit adds, moves or resizes are copied and it is read once more.
//! Once two reads list the same files, the shard's manifest is created
//! under this cluster's base, only if none is there, and the files copied
//! for an earlier commit that the last one dropped are deleted.
//!
//! Every file is written whole, as a snapshot restore writes it, rather
//! than packed per segment: a writer and a reader of this cluster open that
//! layout today, and packing is a later saving of PUTs.
//!
//! The caller holds what the copy relies on: the index's verified write
//! block on the stock cluster, and a hold on the members' packs, so a file
//! the commit names is not collected while it is read. A copy that fails
//! leaves the files it created under the target shard with no manifest:
//! the caller reclaims the target index's prefix when it gives up.
//!
//! Cost per shard: one register read of the target, one of the source per
//! pass and one more for the last, one create and one ranged GET per buffer
//! for each file copied, one register create, and one DELETE for each file
//! a later commit dropped. No LIST: every key and length is in the commit.

use std::collections::HashMap;
use std::sync::Arc;

use oss_blob::state::{BlobState, StateStore};
use oss_blob::{BlobError, BlobResult, BlobStore, ChunkSource, ReadOnlyStore, SwapOutcome};
use oss_format::{
    CommitManifest, FileLocation, ManifestEntry, ManifestFile, ShardRef, StockFileCheck,
    encode_manifest_with_docs,
};

use crate::ranged_source::{RangedSource, StoreRanges};
use crate::snapshot_restore::{CopyBuffers, FIRST_TERM_DIR, RestoreError};

/// How many times a shard's files may change under the copy before it
/// gives up: under the release's write block only a merge publishes.
const MAX_MOVES: u32 = 8;

/// What one shard's copy did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopiedShard {
    /// Files copied, counting a file copied again in a later pass.
    pub files: u64,
    /// Bytes copied.
    pub bytes: u64,
    /// Reads of the source commit that found its files changed.
    pub moved: u32,
    /// Whether a manifest landed: false for a shard the member never
    /// published, which holds no document and is empty here too.
    pub landed: bool,
}

/// A commit's files as `(location, length)` by name.
type Files = HashMap<String, (String, u64)>;

/// Copies shards of one index from the stock members' base to this
/// cluster's base, in one store.
pub struct ReleaseCopy {
    /// Writes and the target's registers.
    store: Arc<dyn BlobStore>,
    state: Arc<dyn StateStore>,
    /// Reads of the source, refusing any write.
    source: Arc<dyn BlobStore>,
    source_state: Arc<dyn StateStore>,
    from_base: String,
    to_base: String,
}

impl ReleaseCopy {
    /// A copy over `store`, from the stock members' `from_base` to this
    /// cluster's `to_base`, registers in the store's.
    ///
    /// # Errors
    ///
    /// [`RestoreError::Unsupported`] when one base is the other or holds
    /// it: the copy would write under the stock base.
    pub fn new(
        store: Arc<dyn BlobStore>,
        from_base: &str,
        to_base: &str,
    ) -> Result<Self, RestoreError> {
        if from_base.starts_with(to_base) || to_base.starts_with(from_base) {
            return Err(RestoreError::Unsupported(
                "the stock base and this cluster's base overlap",
            ));
        }
        // ALLOC: two adapters and a view, once a release.
        let source: Arc<dyn BlobStore> = Arc::new(ReadOnlyStore::new(Arc::clone(&store)));
        Ok(Self {
            state: Arc::new(BlobState::new(Arc::clone(&store))),
            source_state: Arc::new(BlobState::new(Arc::clone(&source))),
            source,
            store,
            // ALLOC: two base paths a release.
            from_base: from_base.to_owned(),
            to_base: to_base.to_owned(),
        })
    }

    /// This copy, the target's registers in `state` and the source's in
    /// `source_state`, which it only reads.
    #[must_use]
    pub fn with_states(
        mut self,
        state: Arc<dyn StateStore>,
        source_state: Arc<dyn StateStore>,
    ) -> Self {
        self.state = state;
        self.source_state = source_state;
        self
    }

    /// Whether shard `shard` of `index` with uuid `uuid` has a manifest
    /// under this cluster's base: one read into `record_buf`, which need
    /// not fit the manifest.
    ///
    /// # Errors
    ///
    /// The store failing, or a name that cannot prefix a key.
    pub fn landed(
        &self,
        (index, uuid, shard): (&str, &str, u32),
        record_buf: &mut [u8],
    ) -> Result<bool, RestoreError> {
        let at = ShardRef { index, uuid, shard };
        let key = at.manifest_key(&self.to_base)?;
        match self.state.read(&key, record_buf) {
            Ok(read) => Ok(read.is_some()),
            // A manifest larger than the buffer is there.
            Err(e) if e.is_short_buffer() => Ok(true),
            Err(e) => Err(e.into()),
        }
    }

    /// Removes what a release copied of shard `shard` of `index` with uuid
    /// `uuid` under this cluster's base: its manifest first, so the shard
    /// reads as never landed, then every blob under its path.
    ///
    /// # Errors
    ///
    /// The store failing, or a name that cannot prefix a key.
    pub fn reclaim(&self, (index, uuid, shard): (&str, &str, u32)) -> Result<(), RestoreError> {
        let at = ShardRef { index, uuid, shard };
        self.state.remove(&at.manifest_key(&self.to_base)?)?;
        Ok(crate::lifecycle::clear_shard(
            self.store.as_ref(),
            &at.base_path(&self.to_base)?,
        )?)
    }

    /// Copies shard `shard` of the index `index` with uuid `uuid` and lands
    /// its manifest. `record_buf` holds one register value; `cancel` is
    /// asked before each file.
    ///
    /// # Errors
    ///
    /// [`RestoreError::Conflict`] when this cluster already holds a
    /// manifest for the shard (a resumed release's earlier landing: this
    /// uuid's), found before any file is copied; [`RestoreError::Unsupported`]
    /// for a commit that kept changing or names a file only node disks
    /// hold; [`RestoreError::Cancelled`]; otherwise the store's or the
    /// record's error, a file that fails its footer check among them.
    pub fn copy_shard(
        &self,
        (index, uuid, shard): (&str, &str, u32),
        record_buf: &mut [u8],
        buffers: &mut CopyBuffers<'_>,
        cancel: &dyn Fn() -> bool,
    ) -> Result<CopiedShard, RestoreError> {
        let at = ShardRef { index, uuid, shard };
        let to_key = at.manifest_key(&self.to_base)?;
        if self.state.read(&to_key, record_buf)?.is_some() {
            return Err(RestoreError::Conflict { shard });
        }
        let from_key = at.manifest_key(&self.from_base)?;
        let mut done = CopiedShard {
            files: 0,
            bytes: 0,
            moved: 0,
            landed: false,
        };
        let Some(mut seen) = self.read_commit(&from_key, record_buf)? else {
            return Ok(done);
        };
        // ALLOC: one entry a file copied, at most MAX_MOVES + 1 commits' files.
        let mut copied = Files::new();
        loop {
            let files = files_of(&CommitManifest::parse(&seen)?)?;
            let failed = self.copy_files(&at, &files, &mut copied, &mut done, buffers, cancel);
            let again = self.read_commit(&from_key, record_buf)?;
            let moved = match &again {
                Some(again) => files_of(&CommitManifest::parse(again)?)? != files,
                None => true,
            };
            match (failed, moved) {
                (Ok(()), false) => return self.land(&at, &to_key, &seen, &copied, done),
                (Err(e), false) | (Err(e @ RestoreError::Cancelled), true) => return Err(e),
                // A file read may have failed because the commit moved past
                // it: the member's collector may have taken it.
                (_, true) => {}
            }
            done.moved = done.moved.saturating_add(1);
            let Some(again) = again.filter(|_| done.moved < MAX_MOVES) else {
                return Err(RestoreError::Unsupported(
                    "the shard's commit kept changing while it was copied",
                ));
            };
            seen = again;
        }
    }

    /// Copies each file of `files` that `copied` does not hold at the same
    /// location and length.
    fn copy_files(
        &self,
        at: &ShardRef<'_>,
        files: &Files,
        copied: &mut Files,
        done: &mut CopiedShard,
        buffers: &mut CopyBuffers<'_>,
        cancel: &dyn Fn() -> bool,
    ) -> Result<(), RestoreError> {
        let whole = FileLocation::Whole {
            term_dir: FIRST_TERM_DIR,
        };
        for (name, held) in files {
            if cancel() {
                return Err(RestoreError::Cancelled);
            }
            if copied.get(name) == Some(held) {
                continue;
            }
            let (location, length) = held;
            let parsed = FileLocation::parse(location)?;
            let (key, offset) = at.blob_key(&self.from_base, name, &parsed)?;
            let (dest, _) = at.blob_key(&self.to_base, name, &whole)?;
            let mut body = Checked {
                check: StockFileCheck::measured(*length, 0)?,
                inner: RangedSource {
                    store: &StoreRanges(self.source.as_ref()),
                    key: &key,
                    start: offset,
                    length: *length,
                    done: 0,
                    scratch: &mut *buffers.read,
                },
            };
            // Taken already: the same file, by an earlier pass or runner.
            self.store
                .create_if_absent(&dest, &mut body, &mut *buffers.write)?;
            done.files = done.files.saturating_add(1);
            done.bytes = done.bytes.saturating_add(*length);
            // ALLOC: one entry a file copied, bounded as the map is.
            copied.insert(name.clone(), held.clone());
        }
        Ok(())
    }

    /// The source commit's register value, or `None` when the shard was
    /// never published. Cost: one register read.
    fn read_commit(&self, key: &str, buf: &mut [u8]) -> Result<Option<Vec<u8>>, RestoreError> {
        let Some(read) = self.source_state.read(key, buf)? else {
            return Ok(None);
        };
        // ALLOC: one register value a pass, at most the caller's record buffer.
        Ok(Some(buf.get(..read.len).unwrap_or_default().to_vec()))
    }

    /// Creates the shard's manifest under this cluster's base, every file
    /// of `commit` whole in the first-term container, its document count
    /// and pruning digest kept; then deletes the files copied for an
    /// earlier commit that this one dropped. Cost: one register create and
    /// one DELETE a dropped file.
    fn land(
        &self,
        at: &ShardRef<'_>,
        to_key: &str,
        commit: &[u8],
        copied: &Files,
        mut done: CopiedShard,
    ) -> Result<CopiedShard, RestoreError> {
        let manifest = CommitManifest::parse(commit)?;
        let location = FileLocation::Whole {
            term_dir: FIRST_TERM_DIR,
        };
        // ALLOC: one entry a file of the commit, at most the manifest's file bound.
        let mut entries = Vec::with_capacity(manifest.files().len());
        for file in manifest.files() {
            entries.push(ManifestEntry {
                name: file.name.as_ref(),
                location: location.encode(),
                length: known_length(file)?,
            });
        }
        let docs = u64::try_from(manifest.docs).ok();
        let bytes =
            encode_manifest_with_docs(1, None, &entries, -1, -1, manifest.digest.as_ref(), docs)?;
        if let SwapOutcome::Conflict(_) = self.state.create(to_key, &bytes)? {
            return Err(RestoreError::Conflict { shard: at.shard });
        }
        for name in copied.keys() {
            if manifest.files().iter().all(|f| f.name.as_ref() != name) {
                let (key, _) = at.blob_key(&self.to_base, name, &location)?;
                self.store.delete(&key)?;
            }
        }
        done.landed = true;
        Ok(done)
    }
}

/// A commit's files as `(location, length)` by name.
///
/// # Errors
///
/// [`RestoreError::Unsupported`] for a file only node disks hold, or one
/// with no length.
fn files_of(manifest: &CommitManifest<'_>) -> Result<Files, RestoreError> {
    // ALLOC: one entry a file, at most the manifest's file bound.
    let mut files = Files::with_capacity(manifest.files().len());
    for file in manifest.files() {
        if matches!(file.location, FileLocation::OnDisks { .. }) {
            return Err(RestoreError::Unsupported(
                "a committed file is held only by node disks",
            ));
        }
        // ALLOC: one name and location a file, bounded as the map is.
        files.insert(
            file.name.to_string(),
            (file.location.encode(), known_length(file)?),
        );
    }
    Ok(files)
}

/// A file's recorded length, else its location's range length.
fn known_length(file: &ManifestFile<'_>) -> Result<u64, RestoreError> {
    file.length
        .or_else(|| file.location.range().map(|(_, n)| n))
        .ok_or(RestoreError::Unsupported(
            "a committed file has no recorded length",
        ))
}

/// A copied file's bytes, each fed to its footer check; the last fill
/// fails when the CRC does not match, before the object is stored.
struct Checked<'a> {
    check: StockFileCheck,
    inner: RangedSource<'a>,
}

impl ChunkSource for Checked<'_> {
    fn len(&self) -> u64 {
        self.inner.length
    }

    fn fill(&mut self, buf: &mut [u8]) -> BlobResult<usize> {
        let n = self.inner.fill(buf)?;
        let bytes = buf.get(..n).unwrap_or_default();
        self.check
            .update(bytes)
            .map_err(|_| BlobError::Stream("a copied file is not its recorded length"))?;
        if self.inner.done >= self.inner.length {
            self.check
                .finish_crc()
                .map_err(|_| BlobError::Stream("a copied file fails its footer checksum"))?;
        }
        Ok(n)
    }

    fn rewind(&mut self) -> BlobResult<()> {
        self.check.reset();
        self.inner.rewind()
    }
}

#[cfg(test)]
#[path = "release_copy_tests.rs"]
mod tests;
