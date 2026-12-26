//! Restoring one index of a stock OpenSearch snapshot: the descriptor from
//! the stock index's metadata, then each shard's files copied from the
//! source repository, whole, into the new index's first-term container.
//!
//! A file's chunks are read in ranges of one buffer and written as one blob
//! of the restored index, so memory is two buffers whatever its length. The
//! Lucene footer CRC is checked as the bytes pass, and the length against
//! the file list; a file that fails fails the restore and the caller deletes
//! the index. No LIST: the shard snapshot names every chunk.

use oss_blob::{BlobError, BlobResult, BlobStore, ByteRange, ChunkSource, SwapOutcome};
use oss_format::{
    FileLocation, FormatError, ManifestEntry, RestoreIndex,
    STOCK_MAX_LANDING_BYTES as MAX_RECORD_BYTES, ShardRef, StockFile, StockFileCheck,
    StockLandingRecord as Record, StockLandingState as State, encode_manifest, is_blob_name,
};

use crate::descriptors::DescriptorStore;
use crate::snapshot_restore::{CopyBuffers, FIRST_TERM_DIR, RestoreError, SnapshotRestorer};
use crate::stock_delta::{StockLanding, holds_exactly};

/// The repository files are read from: a store the node only reads, and
/// the key prefix of the repository in it (empty, or ending in `/`).
pub struct StockSource<'a> {
    /// The source store.
    pub store: &'a dyn BlobStore,
    /// The repository's prefix in it.
    pub prefix: &'a str,
}

/// One shard of a stock index to copy.
pub struct StockShardCopy<'a> {
    /// The stock index's id, the directory under `indices/`.
    pub index_id: &'a str,
    /// The shard number.
    pub shard: u32,
    /// The shard snapshot's files.
    pub files: &'a [StockFile],
}

/// What [`SnapshotRestorer::land_stock_shard`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Landed {
    /// The files were copied and the manifest created.
    Copied,
    /// The manifest was already there.
    Already,
    /// The shard held an earlier landing of the same stock shard: only the
    /// files it did not hold were copied.
    Delta {
        /// Files kept from the earlier landing.
        kept: usize,
        /// Files copied.
        copied: usize,
    },
}

/// Passes of [`SnapshotRestorer::land_stock_shard`] before a shard whose
/// registers keep moving is refused.
const PASSES: usize = 4;

fn refused(why: &'static str) -> RestoreError {
    RestoreError::Format(FormatError::Corrupt {
        what: "stock repository",
        reason: why,
    })
}

impl SnapshotRestorer {
    /// Creates `target` with `uuid` from `source`, the native form of the
    /// stock index (its `shards` empty), then copies each of `shards` from
    /// `from` and lands each shard's manifest.
    ///
    /// Cost: a descriptor create, then for each file one write and, for each
    /// chunk, one ranged read for each buffer of it (none for a virtual
    /// file), and one manifest create for each shard. No LIST.
    ///
    /// # Errors
    ///
    /// [`RestoreError::Format`] for a name that is not a blob name or a file
    /// whose bytes do not match its listing; [`RestoreError::Blob`] when
    /// a chunk is missing or short; otherwise the failing step's error.
    #[allow(clippy::too_many_arguments)]
    pub fn restore_stock_index(
        &self,
        descriptors: &DescriptorStore,
        from: &StockSource<'_>,
        source: &RestoreIndex,
        shards: &[StockShardCopy<'_>],
        target: &str,
        uuid: &str,
        now_millis: i64,
        record_buf: &mut [u8],
        buffers: &mut CopyBuffers<'_>,
    ) -> Result<(), RestoreError> {
        self.restore_with(
            descriptors,
            source,
            target,
            uuid,
            now_millis,
            record_buf,
            |me| {
                for shard in shards {
                    me.restore_stock_shard(from, shard, target, uuid, buffers)?;
                }
                Ok(())
            },
        )
    }

    /// Copies `shard` from `from` into the shard of index `target` with
    /// `uuid`, created elsewhere (by a stock cluster's restore, the index's
    /// descriptor not this restorer's), then lands its manifest and the
    /// shard's landing record (crate::stock_delta). A shard whose manifest
    /// is already this snapshot's, by its bytes or by the record, is not
    /// copied again. A shard holding an earlier landing of the same stock
    /// shard, untouched since, takes this snapshot as a delta: only the
    /// files the earlier snapshot did not hold are copied. Any other
    /// manifest (a writer published since, no record) is
    /// [`RestoreError::Conflict`] or [`RestoreError::NoDelta`], never taken
    /// for the snapshot's. `keep_going` is asked before each file and before
    /// the manifest: a copy told to stop lands no manifest.
    ///
    /// Cost: a manifest and a record read, then as
    /// [`Self::restore_stock_index`] for one shard and a record create when
    /// it copies whole, or as `land_delta` for a delta. No LIST.
    ///
    /// # Errors
    ///
    /// As [`Self::restore_stock_index`]; [`RestoreError::Conflict`] for a
    /// manifest that is not this snapshot's and no landing, also one longer
    /// than `buffers.read`; [`RestoreError::NoDelta`] for a landing that
    /// cannot take this snapshot as a delta; [`RestoreError::Cancelled`]
    /// when `keep_going` said no.
    pub fn land_stock_shard(
        &self,
        from: &StockSource<'_>,
        shard: &StockShardCopy<'_>,
        (target, uuid): (&str, &str),
        landing: StockLanding<'_>,
        buffers: &mut CopyBuffers<'_>,
        keep_going: &dyn Fn() -> bool,
    ) -> Result<Landed, RestoreError> {
        let to = ShardRef {
            index: target,
            uuid,
            shard: shard.shard,
        };
        let number = shard.shard;
        let key = to.manifest_key(&self.base)?;
        let record_key = self.record_key(&to)?;
        let entries = entries_of(shard)?;
        let manifest = encode_manifest(1, None, &entries, -1, -1)?;
        let mine = |snapshot: &str| snapshot == landing.snapshot_uuid;
        // Each pass reads both registers; a write lost to another writer
        // reads again. A few passes settle any race of members landing the
        // same snapshot.
        for _ in 0..PASSES {
            let held = self.read_register(&key, buffers.read, number)?;
            let record = self.read_register(&record_key, &mut [0u8; MAX_RECORD_BYTES], number)?;
            let parsed = record.as_ref().and_then(|r| Record::parse(&r.value));
            let record_at = record.as_ref().map(|r| r.generation);
            let Some(held) = held else {
                let Some(generation) =
                    self.land_whole(from, shard, &to, &key, &manifest, buffers, keep_going)?
                else {
                    continue;
                };
                self.settle_record(&record_key, record_at, shard, landing, generation)?;
                return Ok(Landed::Copied);
            };
            // This snapshot landed, by this attempt or another: a record of
            // it landed, or pending with the manifest moved off its base (a
            // swap whose record was not settled). A pending one whose
            // manifest is still at its base never swapped.
            let landed_mine = |r: &Record| {
                mine(&r.snapshot)
                    && match &r.state {
                        State::Landed { .. } => true,
                        State::Pending { base, .. } => *base != held.generation,
                    }
            };
            // Byte for byte this snapshot's first landing, with its record
            // or none yet (a crash between the create and the record).
            let first = held.value == manifest && parsed.as_ref().is_none_or(&landed_mine);
            // Its files, whoever published them since (a writer that opened
            // publishes them again, unchanged).
            let same = parsed.as_ref().is_some_and(|r| {
                r.index_id == shard.index_id
                    && landed_mine(r)
                    && holds_exactly(&held.value, shard.files)
            });
            if first || same {
                if !matches!(&parsed, Some(r) if mine(&r.snapshot)
                    && r.state == State::Landed { generation: held.generation })
                {
                    self.settle_record(&record_key, record_at, shard, landing, held.generation)?;
                }
                return Ok(Landed::Already);
            }
            let Some(record) = parsed else {
                return Err(RestoreError::NoDelta {
                    shard: number,
                    why: "the shard holds a manifest no landing recorded",
                });
            };
            if record.index_id != shard.index_id {
                return Err(RestoreError::NoDelta {
                    shard: number,
                    why: "the shard holds a landing of another stock index",
                });
            }
            // The snapshot the manifest was landed from; a pending record's
            // swap never applied, so it is still its `from`.
            let from_snapshot = match &record.state {
                State::Landed { .. } => record.snapshot.clone(),
                State::Pending { from, .. } => from.clone(),
            };
            // Checked before anything is written: a refused delta changes
            // nothing.
            let earlier = self.earlier_listing(from, shard, &from_snapshot)?;
            let old_term = oss_format::CommitManifest::parse(&held.value)?.term;
            let term = landing.term.take(number)?;
            if term <= old_term {
                return Err(RestoreError::NoDelta {
                    shard: number,
                    why: "the manifest's term is not below the term taken for the delta",
                });
            }
            // ALLOC: the record's ids, one record a landing, under MAX_LANDING_BYTES.
            let pending = Record {
                index_id: shard.index_id.to_owned(),
                snapshot: landing.snapshot_uuid.to_owned(),
                state: State::Pending {
                    base: held.generation,
                    from: from_snapshot,
                },
            };
            let at = if record == pending {
                record_at
            } else {
                self.put_record(&record_key, record_at, &pending)?
            };
            let Some(at) = at else {
                continue;
            };
            if let Some((kept, copied)) = self.land_delta(
                from,
                shard,
                &to,
                (landing.snapshot_uuid, term),
                &earlier.files,
                &held,
                (&record_key, at),
                buffers,
                keep_going,
            )? {
                return Ok(Landed::Delta { kept, copied });
            }
        }
        Err(RestoreError::NoDelta {
            shard: number,
            why: "the shard's registers kept moving under the landing",
        })
    }

    fn restore_stock_shard(
        &self,
        from: &StockSource<'_>,
        shard: &StockShardCopy<'_>,
        target: &str,
        uuid: &str,
        buffers: &mut CopyBuffers<'_>,
    ) -> Result<(), RestoreError> {
        let to = ShardRef {
            index: target,
            uuid,
            shard: shard.shard,
        };
        let whole = FileLocation::Whole {
            term_dir: FIRST_TERM_DIR,
        };
        let entries = entries_of(shard)?;
        for file in shard.files {
            let (dest, _) = to.blob_key(&self.base, &file.physical_name, &whole)?;
            let mut body = StockFileSource::new(from, shard, file, &mut *buffers.read)?;
            self.store.put(&dest, &mut body, &mut *buffers.write)?;
        }
        let manifest = encode_manifest(1, None, &entries, -1, -1)?;
        match self
            .state
            .create(&to.manifest_key(&self.base)?, &manifest)?
        {
            SwapOutcome::Applied(_) => Ok(()),
            SwapOutcome::Conflict(_) => Err(RestoreError::Conflict { shard: shard.shard }),
        }
    }
}

/// The manifest entries of `shard`'s files, each whole in the first-term
/// directory, its names checked before any read.
fn entries_of<'s>(shard: &StockShardCopy<'s>) -> Result<Vec<ManifestEntry<'s>>, RestoreError> {
    if !is_blob_name(shard.index_id) {
        return Err(refused("an index id that is not a blob name"));
    }
    let location = FileLocation::Whole {
        term_dir: FIRST_TERM_DIR,
    }
    .encode();
    // ALLOC: one entry a file, at most the shard snapshot's file bound.
    let mut entries = Vec::with_capacity(shard.files.len());
    for file in shard.files {
        if !is_blob_name(&file.physical_name) || !is_blob_name(&file.name) {
            return Err(refused("a file name that is not a blob name"));
        }
        entries.push(ManifestEntry {
            name: &file.physical_name,
            location: location.clone(),
            length: file.length,
        });
    }
    Ok(entries)
}

/// One stock file as a PUT's body: its chunks one after the other, or its
/// inline bytes, each byte fed to the check.
pub(crate) struct StockFileSource<'a> {
    from: &'a StockSource<'a>,
    dir: String,
    file: &'a StockFile,
    check: StockFileCheck,
    part: u64,
    in_part: u64,
    done: u64,
    scratch: &'a mut [u8],
}

impl<'a> StockFileSource<'a> {
    pub(crate) fn new(
        from: &'a StockSource<'a>,
        shard: &StockShardCopy<'_>,
        file: &'a StockFile,
        scratch: &'a mut [u8],
    ) -> Result<Self, RestoreError> {
        let check = StockFileCheck::new(file.length, &file.checksum)?;
        if file.is_virtual() {
            let inline = file.inline.as_deref().map_or(0, <[u8]>::len);
            if u64::try_from(inline).ok() != Some(file.length) {
                return Err(refused("a virtual file whose bytes are not its length"));
            }
        }
        // ALLOC: one key prefix a shard.
        let dir = format!("{}indices/{}/{}/", from.prefix, shard.index_id, shard.shard);
        Ok(Self {
            from,
            dir,
            file,
            check,
            part: 0,
            in_part: 0,
            done: 0,
            scratch,
        })
    }

    /// The bytes of chunk `part`: all of them but the last chunk's shorter.
    fn part_len(&self, part: u64) -> u64 {
        match self.file.part_size {
            Some(size) => self
                .file
                .length
                .saturating_sub(part.saturating_mul(size))
                .min(size),
            None => self.file.length,
        }
    }
}

fn stream(e: FormatError) -> BlobError {
    // The check's words name no key; the store error carries the reason.
    let _ = e;
    BlobError::Stream("a stock file does not match its listing")
}

impl ChunkSource for StockFileSource<'_> {
    fn len(&self) -> u64 {
        self.file.length
    }

    fn fill(&mut self, buf: &mut [u8]) -> BlobResult<usize> {
        let left = self.file.length.saturating_sub(self.done);
        let want = usize::try_from(left).unwrap_or(usize::MAX).min(buf.len());
        if want == 0 {
            return Ok(0);
        }
        let got = if self.file.is_virtual() {
            let start = usize::try_from(self.done).unwrap_or(usize::MAX);
            let bytes = self
                .file
                .inline
                .as_deref()
                .and_then(|b| b.get(start..start.saturating_add(want)))
                .ok_or(BlobError::Stream("a virtual file is shorter than listed"))?;
            buf.get_mut(..want)
                .ok_or(BlobError::Stream("a fill past its buffer"))?
                .copy_from_slice(bytes);
            want
        } else {
            if self.in_part >= self.part_len(self.part) {
                self.part = self.part.saturating_add(1);
                self.in_part = 0;
            }
            let room = self.part_len(self.part).saturating_sub(self.in_part);
            let want = want.min(usize::try_from(room).unwrap_or(usize::MAX));
            // ALLOC: one key a chunk read, at most 200 bytes.
            let key = [self.dir.as_str(), &self.file.part_name(self.part)].concat();
            let range = ByteRange::From {
                start: self.in_part,
                len: u64::try_from(want).unwrap_or(u64::MAX),
            };
            let mut filled = 0usize;
            let mut sink = |chunk: &[u8]| -> BlobResult<()> {
                let end = filled.saturating_add(chunk.len());
                buf.get_mut(filled..end)
                    .ok_or(BlobError::Stream("a read returned more than asked"))?
                    .copy_from_slice(chunk);
                filled = end;
                Ok(())
            };
            self.from
                .store
                .get(&key, range, &mut *self.scratch, &mut sink)?;
            if filled != want {
                return Err(BlobError::Stream("a stock chunk is shorter than listed"));
            }
            self.in_part = self
                .in_part
                .saturating_add(u64::try_from(want).unwrap_or(0));
            want
        };
        let bytes = buf.get(..got).unwrap_or(&[]);
        self.check.update(bytes).map_err(stream)?;
        self.done = self.done.saturating_add(u64::try_from(got).unwrap_or(0));
        if self.done == self.file.length {
            self.check.finish().map_err(stream)?;
        }
        Ok(got)
    }

    fn rewind(&mut self) -> BlobResult<()> {
        self.part = 0;
        self.in_part = 0;
        self.done = 0;
        self.check.reset();
        Ok(())
    }
}
