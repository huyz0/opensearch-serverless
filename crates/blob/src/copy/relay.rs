//! [`RelayCopier`]: copies blobs from any [`BlobStore`] to local disk, or,
//! through [`RelayCopier::from_source`], from a borrowed [`RangeSource`]
//! (a writer's own files, docs/specs/ebs-accept).

use std::io::Write;
use std::sync::Arc;

use super::footer::RunCheck;
use super::{Blob, CopyReport, Extents, Pace, ShardCopier, local_key};
use crate::chunk::ChunkSink;
use crate::error::{BlobError, BlobResult};
use crate::fs::{FsStore, io_error};
use crate::store::{BlobStore, ByteRange, CreateOutcome, GetOutcome};

/// What a copy reads extents from: a ranged read of a blob key, streamed
/// to a sink through a caller's buffer, as [`BlobStore::get`] does. Every
/// store is one; a writer's own files are another, borrowed for one copy.
pub trait RangeSource: Send + Sync {
    /// Streams `range` of blob `key` to `sink` through `buf`.
    ///
    /// # Errors
    ///
    /// [`BlobError::NotFound`] for a key or range the source does not
    /// hold; the source's own errors; the sink's.
    fn get_range(
        &self,
        key: &str,
        range: ByteRange,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome>;
}

impl<T: BlobStore + ?Sized> RangeSource for T {
    fn get_range(
        &self,
        key: &str,
        range: ByteRange,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        self.get(key, range, buf, sink)
    }
}

/// A [`ShardCopier`] that reads each extent from a source store (S3, or a
/// peer's read-only store) with one ranged GET and writes it locally under
/// its [`local_key`] with [`FsStore::create_streamed`]. With an
/// [`Extents`] index, every extent copied or found present is recorded in
/// it.
pub struct RelayCopier {
    source: Arc<dyn BlobStore>,
    pace: Arc<dyn Pace>,
    extents: Option<Arc<Extents>>,
}

impl RelayCopier {
    /// A copier reading from `source`, charging every chunk to `pace`.
    #[must_use]
    pub fn new(source: Arc<dyn BlobStore>, pace: Arc<dyn Pace>) -> Self {
        Self {
            source,
            pace,
            extents: None,
        }
    }

    /// Records every extent held after a copy in `extents`.
    #[must_use]
    pub fn with_extents(mut self, extents: Arc<Extents>) -> Self {
        self.extents = Some(extents);
        self
    }

    /// A copier with this one's pace and extents index, reading from
    /// `source` instead, for as long as `source` is borrowed.
    #[must_use]
    pub fn from_source<'a>(&'a self, source: &'a dyn RangeSource) -> SourcedCopier<'a> {
        SourcedCopier {
            source,
            pace: &*self.pace,
            extents: self.extents.as_deref(),
        }
    }
}

/// A store as a [`RangeSource`], since a `dyn BlobStore` does not coerce
/// to one.
struct StoreSource<'a>(&'a dyn BlobStore);

impl RangeSource for StoreSource<'_> {
    fn get_range(
        &self,
        key: &str,
        range: ByteRange,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        self.0.get(key, range, buf, sink)
    }
}

/// A [`RelayCopier`]'s pace and index over a borrowed source.
pub struct SourcedCopier<'a> {
    source: &'a dyn RangeSource,
    pace: &'a dyn Pace,
    extents: Option<&'a Extents>,
}

impl SourcedCopier<'_> {
    fn held(&self, blob: Blob<'_>) -> BlobResult<()> {
        match self.extents {
            Some(extents) => extents.hold(blob.key, blob.offset, blob.len),
            None => Ok(()),
        }
    }

    /// Copies one extent not yet local: a ranged GET of the source
    /// streamed into a conditional create. An empty extent reads nothing.
    /// An extent that names its files has each one checked against its own
    /// footer as it streams: a mismatch fails the create, so no file is
    /// left.
    fn copy_one(
        &self,
        blob: Blob<'_>,
        local: &str,
        into: &FsStore,
        buf: &mut [u8],
    ) -> BlobResult<CreateOutcome> {
        let source = self.source;
        let pace = self.pace;
        let range = ByteRange::From {
            start: blob.offset,
            len: blob.len,
        };
        let mut check = match blob.files {
            [] => None,
            files => Some(RunCheck::new(files, blob.len)?),
        };
        let mut corrupt = None;
        let created = into.create_streamed(local, blob.len, &mut |w: &mut dyn Write| {
            if blob.len == 0 {
                return Ok(());
            }
            source.get_range(blob.key, range, buf, &mut |chunk: &[u8]| {
                if let Some(check) = check.as_mut()
                    && let Err(e) = check.feed(chunk)
                {
                    corrupt = Some(e);
                    return Err(BlobError::Stream("copied bytes are corrupt"));
                }
                w.write_all(chunk).map_err(|e| io_error(&e))?;
                pace.charge(chunk.len() as u64);
                Ok(())
            })?;
            if let Some(check) = &check
                && let Err(e) = check.finish()
            {
                corrupt = Some(e);
                return Err(BlobError::Stream("copied bytes are corrupt"));
            }
            Ok(())
        });
        // The check's own error, not the stream's that carried it out.
        match corrupt {
            Some(e) => Err(e),
            None => created,
        }
    }
}

impl ShardCopier for RelayCopier {
    fn copy(&self, blobs: &[Blob<'_>], into: &FsStore, buf: &mut [u8]) -> BlobResult<CopyReport> {
        let store = StoreSource(&*self.source);
        self.from_source(&store).copy(blobs, into, buf)
    }
}

impl ShardCopier for SourcedCopier<'_> {
    fn copy(&self, blobs: &[Blob<'_>], into: &FsStore, buf: &mut [u8]) -> BlobResult<CopyReport> {
        let mut report = CopyReport::default();
        for &blob in blobs {
            let local = local_key(blob.key, blob.offset, blob.len);
            match into.head(&local)? {
                Some(meta) if meta.len == blob.len => {
                    self.held(blob)?;
                    report.present = report.present.saturating_add(1);
                    continue;
                }
                // A file left with another length (a crash outside the
                // conditional create, a bad disk): replace it.
                Some(_) => into.delete(&local)?,
                None => {}
            }
            // Another copy of the same extent may have won the create; its
            // bytes are the same immutable bytes, so it counts as present.
            // The index slot is taken before the GET, so a full index costs
            // no request and leaves no file; a failed copy gives it back.
            self.held(blob)?;
            let outcome = match self.copy_one(blob, &local, into, buf) {
                Ok(outcome) => outcome,
                Err(e) => {
                    if let Some(extents) = self.extents {
                        extents.release(blob.key, blob.offset, blob.len);
                    }
                    return Err(e);
                }
            };
            match outcome {
                CreateOutcome::Created => {
                    report.copied = report.copied.saturating_add(1);
                    report.bytes = report.bytes.saturating_add(blob.len);
                }
                CreateOutcome::AlreadyExists => {
                    report.present = report.present.saturating_add(1);
                }
            }
        }
        Ok(report)
    }
}
