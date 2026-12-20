//! The files a replica's log lives in, behind a seam so the simulation can
//! lose what was not synced, tear writes and fail an fsync.

use std::io;
use std::sync::Arc;

/// One file.
pub trait DiskFile: Send + Sync {
    /// Its length.
    ///
    /// # Errors
    /// The disk failed.
    fn len(&self) -> io::Result<u64>;
    /// Whether it holds no byte.
    ///
    /// # Errors
    /// The disk failed.
    fn is_empty(&self) -> io::Result<bool> {
        Ok(self.len()? == 0)
    }
    /// Appends `bytes` at its end; part of them may be written if it fails.
    ///
    /// # Errors
    /// The disk failed.
    fn append(&self, bytes: &[u8]) -> io::Result<()>;
    /// Fills `buf` from `offset`.
    ///
    /// # Errors
    /// The disk failed or the file is shorter.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
    /// Makes everything appended durable. A failure is final for the
    /// file: what was appended may or may not survive, and a retry proves
    /// nothing.
    ///
    /// # Errors
    /// The disk failed.
    fn sync(&self) -> io::Result<()>;
    /// Cuts the file to `len`.
    ///
    /// # Errors
    /// The disk failed.
    fn truncate(&self, len: u64) -> io::Result<()>;
}

/// The directory.
pub trait Disk: Send + Sync {
    /// The names in the directory.
    ///
    /// # Errors
    /// The disk failed.
    fn names(&self) -> io::Result<Vec<String>>;
    /// Opens `name`; with `create`, makes it and fails if it exists.
    ///
    /// # Errors
    /// The disk failed, or the file exists (create) or not (open).
    fn open(&self, name: &str, create: bool) -> io::Result<Arc<dyn DiskFile>>;
    /// Removes `name`.
    ///
    /// # Errors
    /// The disk failed.
    fn remove(&self, name: &str) -> io::Result<()>;
    /// Makes the directory's entries durable: files created or removed
    /// before it are there after a crash.
    ///
    /// # Errors
    /// The disk failed.
    fn sync_dir(&self) -> io::Result<()>;
}
