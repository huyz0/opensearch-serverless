//! A snapshot file streamed into the backup store, and its CRC.

use oss_blob::{BlobError, ChunkSource};
use oss_state::backup::Entry;
use oss_state::disk::DiskFile;
use oss_state::host::Export;

use super::{CHUNK, Target};

// A snapshot file as a PUT body.
struct FileSource<'a> {
    file: &'a dyn DiskFile,
    len: u64,
    at: u64,
}

impl ChunkSource for FileSource<'_> {
    fn len(&self) -> u64 {
        self.len
    }

    fn fill(&mut self, buf: &mut [u8]) -> oss_blob::BlobResult<usize> {
        let left = self.len.saturating_sub(self.at);
        let n = usize::try_from(left).unwrap_or(usize::MAX).min(buf.len());
        let part = buf
            .get_mut(..n)
            .ok_or(BlobError::Stream("buffer shorter than its length"))?;
        self.file
            .read_at(self.at, part)
            .map_err(|_| BlobError::Stream("the snapshot file could not be read"))?;
        self.at = self.at.saturating_add(n as u64);
        Ok(n)
    }

    fn rewind(&mut self) -> oss_blob::BlobResult<()> {
        self.at = 0;
        Ok(())
    }
}

// CRC32 of a whole file, read in chunks.
fn crc_of(file: &dyn DiskFile, len: u64) -> Result<u32, String> {
    let mut h = crc32fast::Hasher::new();
    let mut buf = vec![0; CHUNK];
    let mut at = 0u64;
    while at < len {
        let n = usize::try_from(len.saturating_sub(at))
            .unwrap_or(CHUNK)
            .min(CHUNK);
        let part = buf.get_mut(..n).ok_or("a chunk past its buffer")?;
        file.read_at(at, part)
            .map_err(|e| format!("reading a snapshot: {e}"))?;
        h.update(part);
        at = at.saturating_add(n as u64);
    }
    Ok(h.finalize())
}

/// Uploads `export` of `group` under `key` (create-if-absent: a file
/// already there is the same snapshot) and returns its set entry.
///
/// # Errors
/// The file could not be read or the store failed.
pub(super) fn upload(
    target: &Target,
    group: u64,
    key: String,
    export: &Export,
) -> Result<Entry, String> {
    let file = export.file.as_ref();
    let crc = crc_of(file, export.len)?;
    let mut body = FileSource {
        file,
        len: export.len,
        at: 0,
    };
    let mut buf = vec![0; CHUNK];
    // A file already there under this key is the same group at the same
    // index, term and digest: the same registers.
    target
        .store
        .create_if_absent(&target.key(&key), &mut body, &mut buf)
        .map_err(|e| format!("uploading group {group}: {e}"))?;
    Ok(Entry {
        group,
        index: export.meta.index,
        term: export.meta.term,
        digest: export.meta.digest,
        len: export.len,
        crc,
        key,
    })
}

#[cfg(all(test, feature = "writer"))]
#[path = "scale_tests.rs"]
mod scale_tests;
