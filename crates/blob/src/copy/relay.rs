//! [`RelayCopier`]: copies blobs from any [`BlobStore`] to local disk.

use std::io::Write;
use std::sync::Arc;

use super::footer::RunCheck;
use super::{Blob, CopyReport, Extents, Pace, ShardCopier, local_key};
use crate::error::{BlobError, BlobResult};
use crate::fs::{FsStore, io_error};
use crate::store::{BlobStore, ByteRange, CreateOutcome};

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

    fn held(&self, blob: Blob<'_>) -> BlobResult<()> {
        match &self.extents {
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
        let source = &*self.source;
        let pace = &*self.pace;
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
            source.get(blob.key, range, buf, &mut |chunk: &[u8]| {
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
                    if let Some(extents) = &self.extents {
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
