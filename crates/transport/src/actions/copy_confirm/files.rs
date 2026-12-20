//! The files a copy confirmation names, and cutting a commit's files into
//! requests.

#[cfg(doc)]
use super::MAX_CONFIRM_KEY_BYTES;
use super::{MAX_CONFIRM_BYTES, MAX_CONFIRM_FILES};

/// One extent of a blob a holder copies.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct CopyFile {
    /// The blob's key.
    pub key: String,
    /// The extent's first byte.
    pub offset: u64,
    /// The extent's length.
    pub len: u64,
}

/// Encoded bytes of one file at most: its key, the key's length prefix
/// and two numbers of up to 10 bytes each.
#[must_use]
pub fn file_bytes(file: &CopyFile) -> usize {
    file.key.len().saturating_add(25)
}

/// Cuts `files` into requests' worth, in order: each at most
/// [`MAX_CONFIRM_FILES`] files and [`MAX_CONFIRM_BYTES`] by
/// [`file_bytes`]. A file whose key passes [`MAX_CONFIRM_KEY_BYTES`] still
/// gets a batch, and writing that request fails.
#[must_use]
pub fn split_files(files: Vec<CopyFile>) -> Vec<Vec<CopyFile>> {
    // ALLOC: one batch a request; the commit's files are moved, not copied.
    let mut batches: Vec<Vec<CopyFile>> = Vec::new();
    let mut bytes = 0usize;
    for file in files {
        let len = file_bytes(&file);
        let full = batches.last().is_none_or(|b| {
            b.len() >= MAX_CONFIRM_FILES || bytes.saturating_add(len) > MAX_CONFIRM_BYTES
        });
        if full {
            // ALLOC: one request's files, at most `MAX_CONFIRM_FILES`.
            batches.push(Vec::new());
            bytes = 0;
        }
        bytes = bytes.saturating_add(len);
        if let Some(batch) = batches.last_mut() {
            batch.push(file);
        }
    }
    batches
}
