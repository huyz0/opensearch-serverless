//! [`RelayCopier`]: copies blobs from any [`BlobStore`] to local disk.

use std::io::Write;
use std::sync::Arc;

use super::{Blob, CopyReport, Pace, ShardCopier};
use crate::error::BlobResult;
use crate::fs::{FsStore, io_error};
use crate::store::{BlobStore, ByteRange, CreateOutcome};

/// A [`ShardCopier`] that reads each blob from a source store (S3, or a
/// peer's read-only store) and writes it locally with
/// [`FsStore::create_streamed`].
pub struct RelayCopier {
    source: Arc<dyn BlobStore>,
    pace: Arc<dyn Pace>,
}

impl RelayCopier {
    /// A copier reading from `source`, charging every chunk to `pace`.
    #[must_use]
    pub fn new(source: Arc<dyn BlobStore>, pace: Arc<dyn Pace>) -> Self {
        Self { source, pace }
    }

    /// Copies one blob not yet local: a whole GET of the source streamed
    /// into a conditional create.
    fn copy_one(
        &self,
        blob: Blob<'_>,
        into: &FsStore,
        buf: &mut [u8],
    ) -> BlobResult<CreateOutcome> {
        let source = &*self.source;
        let pace = &*self.pace;
        into.create_streamed(blob.key, blob.len, &mut |w: &mut dyn Write| {
            source.get(blob.key, ByteRange::Full, buf, &mut |chunk: &[u8]| {
                w.write_all(chunk).map_err(|e| io_error(&e))?;
                pace.charge(chunk.len() as u64);
                Ok(())
            })?;
            Ok(())
        })
    }
}

impl ShardCopier for RelayCopier {
    fn copy(&self, blobs: &[Blob<'_>], into: &FsStore, buf: &mut [u8]) -> BlobResult<CopyReport> {
        let mut report = CopyReport::default();
        for &blob in blobs {
            match into.head(blob.key)? {
                Some(meta) if meta.len == blob.len => {
                    report.present = report.present.saturating_add(1);
                    continue;
                }
                // A file left with another length (a crash outside the
                // conditional create, a bad disk): replace it.
                Some(_) => into.delete(blob.key)?,
                None => {}
            }
            // Another copy of the same key may have won the create; its
            // blob is the same immutable bytes, so it counts as present.
            match self.copy_one(blob, into, buf)? {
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
