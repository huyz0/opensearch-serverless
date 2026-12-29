//! What a copy of one shard's files between bases shares: a commit's files
//! by name, and a file's bytes checked against its Lucene footer as they
//! stream.

use std::collections::HashMap;

use oss_blob::{BlobError, BlobResult, ChunkSource};
use oss_format::{CommitManifest, FileLocation, ManifestFile, StockFileCheck};

use crate::ranged_source::RangedSource;
use crate::snapshot_restore::RestoreError;

/// A commit's files as `(location, length)` by name.
pub(crate) type Files = HashMap<String, (String, u64)>;

/// A commit's files as `(location, length)` by name.
///
/// # Errors
///
/// [`RestoreError::Unsupported`] for a file only node disks hold, or one
/// with no length.
pub(crate) fn files_of(manifest: &CommitManifest<'_>) -> Result<Files, RestoreError> {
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
pub(crate) fn known_length(file: &ManifestFile<'_>) -> Result<u64, RestoreError> {
    file.length
        .or_else(|| file.location.range().map(|(_, n)| n))
        .ok_or(RestoreError::Unsupported(
            "a committed file has no recorded length",
        ))
}

/// A copied file's bytes, each fed to its footer check; the last fill
/// fails when the CRC does not match, before the object is stored.
pub(crate) struct Checked<'a> {
    pub(crate) check: StockFileCheck,
    pub(crate) inner: RangedSource<'a>,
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
