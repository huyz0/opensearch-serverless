//! A stock snapshot landed into a hybrid shard that already holds an earlier
//! landing of the same stock shard: only the files the earlier snapshot did
//! not hold are copied (docs/specs/stock-switch, the delta restore into a
//! closed target).
//!
//! A landing record, a register beside the shard's manifest, says which
//! snapshot the manifest was landed from. As a stock restore into a closed
//! index, the delta replaces whatever the shard holds with the snapshot,
//! whatever a writer published since the landing (a merge, a write by
//! name). It keeps a file only when the earlier snapshot listed the same
//! repository blob for it and the manifest still holds that file whole at
//! the landed length: a Lucene writer opened on the landing names new files
//! past the landed commit's counters and never makes one of a name it
//! lists, so such a file is the landing's copy.
//!
//! The delta lands at a term taken for it ([`DeltaTerm`]): the caller takes
//! the shard's head one term up, so a writer of an earlier term is fenced
//! by the delta's manifest, no writer can publish at its term while it is
//! taken, no earlier attempt wrote its container, and the next writer
//! takes the term above. The record is swapped to pending before the
//! manifest and to landed after, so a retry, a crash or a second member
//! landing the same snapshot ends in the same manifest. Anything else is
//! refused, and the caller restores in full. The old manifest's files are
//! left to the collector: their containers are below the delta's term.

use std::collections::HashMap;

use oss_blob::SwapOutcome;
use oss_format::{
    CommitManifest, FileLocation, ManifestEntry, ShardRef, StockFile, StockLandingRecord as Record,
    StockLandingState as State, StockShardSnapshot, encode_manifest,
};

use crate::snapshot_restore::{CopyBuffers, FIRST_TERM_DIR, RestoreError, SnapshotRestorer};
use crate::stock_read::{StockReadError, StockRepo};
use crate::stock_restore::{StockFileSource, StockShardCopy, StockSource};

/// The landing record's key under the shard's storage path.
const RECORD: &str = "stock_landing";
/// The term a delta lands at, taken for it: the caller takes the shard's
/// head (one above its term), so no writer publishes at that term and no
/// earlier attempt wrote its container, and gives it back once the landing
/// returns. Asked only for a delta, at most once a landing.
pub trait DeltaTerm {
    /// The term taken for shard `shard`.
    ///
    /// # Errors
    ///
    /// [`RestoreError::NoDelta`] when the head cannot be taken for a
    /// delta (held by a node, or naming writers whose logs would be
    /// replayed over it), or the store failing.
    fn take(&self, shard: u32) -> Result<u64, RestoreError>;
}

/// What the restoring copy lands: the snapshot's uuid, and where a delta's
/// term comes from.
#[derive(Clone, Copy)]
pub struct StockLanding<'a> {
    /// The snapshot's uuid.
    pub snapshot_uuid: &'a str,
    /// Takes the term a delta lands at.
    pub term: &'a dyn DeltaTerm,
}

/// A register's value and generation, as read.
pub(crate) struct Read {
    pub(crate) value: Vec<u8>,
    pub(crate) generation: u64,
}

/// Whether the manifest in `value` names exactly `files`, each with its
/// length: the same data, whoever published it. A write, a delete or a
/// merge always names a file anew, as Lucene never rewrites one.
pub(crate) fn holds_exactly(value: &[u8], files: &[StockFile]) -> bool {
    let Ok(manifest) = CommitManifest::parse(value) else {
        return false;
    };
    // ALLOC: one entry a file of the manifest, at most manifest::MAX_FILES.
    let held: HashMap<&str, Option<u64>> = manifest
        .files()
        .iter()
        .map(|h| (h.name.as_ref(), h.length))
        .collect(); // ALLOC: as above.
    held.len() == files.len()
        && files
            .iter()
            .all(|f| held.get(f.physical_name.as_str()) == Some(&Some(f.length)))
}

fn no_delta(shard: u32, why: &'static str) -> RestoreError {
    RestoreError::NoDelta { shard, why }
}

impl SnapshotRestorer {
    /// The landing record's key of `to`.
    pub(crate) fn record_key(&self, to: &ShardRef<'_>) -> Result<String, RestoreError> {
        let mut key = to.base_path(&self.base)?;
        key.push_str(RECORD);
        Ok(key)
    }

    /// The register at `key`: its value (at most `buf`'s length) and
    /// generation, or `None`.
    pub(crate) fn read_register(
        &self,
        key: &str,
        buf: &mut [u8],
        shard: u32,
    ) -> Result<Option<Read>, RestoreError> {
        match self.state.read(key, buf) {
            Ok(None) => Ok(None),
            Ok(Some(read)) => Ok(Some(Read {
                // ALLOC: one register value, at most the caller's buffer.
                value: buf.get(..read.len).unwrap_or_default().to_vec(),
                generation: read.generation,
            })),
            Err(e) if e.is_short_buffer() => Err(RestoreError::Conflict { shard }),
            Err(e) => Err(e.into()),
        }
    }

    /// Writes `record` at `key`: created when `current` is `None`, else
    /// swapped from its generation. Its generation when it applied.
    pub(crate) fn put_record(
        &self,
        key: &str,
        current: Option<u64>,
        record: &Record,
    ) -> Result<Option<u64>, RestoreError> {
        let value = record.encode();
        let outcome = match current {
            None => self.state.create(key, &value)?,
            Some(generation) => self.state.swap(key, generation, &value)?,
        };
        Ok(match outcome {
            SwapOutcome::Applied(generation) => Some(generation),
            SwapOutcome::Conflict(_) => None,
        })
    }

    /// Copies every file of `shard` into the first-term container and
    /// creates its manifest: its generation when the create applied.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn land_whole(
        &self,
        from: &StockSource<'_>,
        shard: &StockShardCopy<'_>,
        to: &ShardRef<'_>,
        key: &str,
        manifest: &[u8],
        buffers: &mut CopyBuffers<'_>,
        keep_going: &dyn Fn() -> bool,
    ) -> Result<Option<u64>, RestoreError> {
        let whole = FileLocation::Whole {
            term_dir: FIRST_TERM_DIR,
        };
        for file in shard.files {
            if !keep_going() {
                return Err(RestoreError::Cancelled);
            }
            let (dest, _) = to.blob_key(&self.base, &file.physical_name, &whole)?;
            let mut body = StockFileSource::new(from, shard, file, &mut *buffers.read)?;
            self.store.put(&dest, &mut body, &mut *buffers.write)?;
        }
        if !keep_going() {
            return Err(RestoreError::Cancelled);
        }
        Ok(match self.state.create(key, manifest)? {
            SwapOutcome::Applied(generation) => Some(generation),
            SwapOutcome::Conflict(_) => None,
        })
    }

    /// Records `landing` landed at manifest `generation`, over whatever
    /// record is there (read at `at`). A record lost to another member's
    /// write of the same landing is left as theirs.
    pub(crate) fn settle_record(
        &self,
        key: &str,
        at: Option<u64>,
        shard: &StockShardCopy<'_>,
        landing: StockLanding<'_>,
        generation: u64,
    ) -> Result<(), RestoreError> {
        // ALLOC: the record's ids, one record a landing, under MAX_LANDING_BYTES.
        let record = Record {
            index_id: shard.index_id.to_owned(),
            snapshot: landing.snapshot_uuid.to_owned(),
            state: State::Landed { generation },
        };
        self.put_record(key, at, &record)?;
        Ok(())
    }

    /// The shard listing of the earlier snapshot `from` a delta is landed
    /// over: one GET.
    ///
    /// # Errors
    ///
    /// [`RestoreError::NoDelta`] when it is gone or unreadable.
    pub(crate) fn earlier_listing(
        &self,
        source: &StockSource<'_>,
        shard: &StockShardCopy<'_>,
        from: &str,
    ) -> Result<StockShardSnapshot, RestoreError> {
        let number = shard.shard;
        match StockRepo::new(source.store, source.prefix).shard_snapshot(
            shard.index_id,
            number,
            from,
        ) {
            Ok(earlier) => Ok(earlier),
            Err(StockReadError::Missing(_)) => {
                Err(no_delta(number, "the earlier snapshot's listing is gone"))
            }
            Err(StockReadError::Blob(b)) => Err(RestoreError::Blob(b)),
            Err(_) => Err(no_delta(
                number,
                "the earlier snapshot's listing is unreadable",
            )),
        }
    }

    /// Lands `shard` of snapshot `snapshot` at `term` over `manifest`, a
    /// landing of the snapshot that listed `earlier`: copies what `earlier`
    /// did not hold, swaps the manifest from its generation, then the
    /// record. Called with the record already pending and the term taken.
    /// How many files it kept and copied when the manifest swap applied;
    /// `None` when another writer moved it first. The old manifest's files it no longer names are left to
    /// the collector, which takes a container below the manifest's term
    /// once nothing pins it.
    ///
    /// Cost: a read and a create for each new file's chunks and blob, one
    /// manifest swap, one record swap. No LIST.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn land_delta(
        &self,
        source: &StockSource<'_>,
        shard: &StockShardCopy<'_>,
        to: &ShardRef<'_>,
        (snapshot, term): (&str, u64),
        earlier: &[StockFile],
        manifest: &Read,
        (record_key, record_generation): (&str, u64),
        buffers: &mut CopyBuffers<'_>,
        keep_going: &dyn Fn() -> bool,
    ) -> Result<Option<(usize, usize)>, RestoreError> {
        let old = CommitManifest::parse(&manifest.value)?;
        // ALLOC: one entry a file of the earlier snapshot, at most its file bound.
        let before: HashMap<&str, &StockFile> = earlier
            .iter()
            .map(|f| (f.physical_name.as_str(), f))
            .collect(); // ALLOC: as above.
        // ALLOC: one entry a file of the manifest, at most manifest::MAX_FILES.
        let held: HashMap<&str, (&FileLocation<'_>, Option<u64>)> = old
            .files()
            .iter()
            .map(|f| (f.name.as_ref(), (&f.location, f.length)))
            .collect(); // ALLOC: as above.
        let term_dir = format!("t={term}"); // ALLOC: one container name.
        let fresh = FileLocation::Whole {
            term_dir: &term_dir,
        };
        let fresh_text = fresh.encode();
        // ALLOC: one entry a file of this snapshot, at most its file bound.
        let mut entries = Vec::with_capacity(shard.files.len());
        let mut kept_files = 0usize;
        for file in shard.files {
            let kept = (!file.is_virtual())
                .then(|| before.get(file.physical_name.as_str()))
                .flatten()
                .filter(|p| {
                    p.name == file.name && p.length == file.length && p.checksum == file.checksum
                })
                .and_then(|_| held.get(file.physical_name.as_str()))
                .filter(|(location, length)| {
                    matches!(location, FileLocation::Whole { .. }) && *length == Some(file.length)
                });
            if let Some((location, _)) = kept {
                kept_files = kept_files.saturating_add(1);
                entries.push(ManifestEntry {
                    name: &file.physical_name,
                    location: location.encode(),
                    length: file.length,
                });
                continue;
            }
            if !keep_going() {
                return Err(RestoreError::Cancelled);
            }
            let (dest, _) = to.blob_key(&self.base, &file.physical_name, &fresh)?;
            let mut body = StockFileSource::new(source, shard, file, &mut *buffers.read)?;
            // A key already there is this term's copy of this file from an
            // earlier pass of this landing: the term was taken for it.
            self.store
                .create_if_absent(&dest, &mut body, &mut *buffers.write)?;
            entries.push(ManifestEntry {
                name: &file.physical_name,
                location: fresh_text.clone(),
                length: file.length,
            });
        }
        if !keep_going() {
            return Err(RestoreError::Cancelled);
        }
        let value = encode_manifest(term, None, &entries, -1, -1)?;
        let key = to.manifest_key(&self.base)?;
        let generation = match self.state.swap(&key, manifest.generation, &value)? {
            SwapOutcome::Applied(generation) => generation,
            SwapOutcome::Conflict(_) => return Ok(None),
        };
        // ALLOC: the record's ids, one record a landing, under MAX_LANDING_BYTES.
        let landed = Record {
            index_id: shard.index_id.to_owned(),
            snapshot: snapshot.to_owned(),
            state: State::Landed { generation },
        };
        // Lost to another member finishing the same landing: theirs says
        // the same.
        self.put_record(record_key, Some(record_generation), &landed)?;
        Ok(Some((kept_files, entries.len().saturating_sub(kept_files))))
    }
}
