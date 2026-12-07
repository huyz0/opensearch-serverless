//! [`FsStore::create_streamed`]: a conditional create whose body is pushed
//! by the caller (a GET's chunks) rather than pulled from a
//! [`crate::ChunkSource`], so a copy from another store streams straight
//! to disk without holding the blob.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};

use super::path::{RESERVED_DIR, check_fs_key, io_error, resolve, staged_name};
use super::{FsStore, create_dirs, discard, sync_dir};
use crate::error::{BlobError, BlobResult};
use crate::op::S3Op;
use crate::store::CreateOutcome;

impl FsStore {
    /// Creates `key` if absent, with exactly `len` bytes that `fill` writes
    /// into the staged file it is given. The key appears whole, synced, or
    /// not at all: a `fill` error, or a length other than `len`, leaves no
    /// object under `key`. Recorded as one PUT attempt, as
    /// [`crate::BlobStore::create_if_absent`] is.
    ///
    /// # Errors
    ///
    /// `fill`'s error; [`BlobError::InvalidArgument`] for a bad key or a
    /// wrong length; an I/O error mapped as the store maps them.
    pub fn create_streamed(
        &self,
        key: &str,
        len: u64,
        fill: &mut dyn FnMut(&mut dyn Write) -> BlobResult<()>,
    ) -> BlobResult<CreateOutcome> {
        check_fs_key(key)?;
        let target = resolve(&self.root, key);
        let outcome = self.attempt(S3Op::Put, || {
            if fs::symlink_metadata(&target).is_ok() {
                return Ok(CreateOutcome::AlreadyExists);
            }
            let parent = target
                .parent()
                .ok_or(BlobError::InvalidArgument("key with no parent"))?;
            let reserved = parent.join(RESERVED_DIR);
            create_dirs(&reserved)?;
            let staged = reserved.join(staged_name());
            let written = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&staged)
                .map_err(|e| io_error(&e))
                .and_then(|file| {
                    let mut capped = Capped { file, left: len };
                    fill(&mut capped)?;
                    let file = capped.file;
                    let got = file.metadata().map_err(|e| io_error(&e))?.len();
                    if got != len {
                        return Err(BlobError::InvalidArgument(
                            "streamed body differs from its declared length",
                        ));
                    }
                    file.sync_all().map_err(|e| io_error(&e))
                });
            if let Err(e) = written {
                discard(&staged);
                return Err(e);
            }
            let linked = fs::hard_link(&staged, &target);
            discard(&staged);
            if let Err(e) = linked {
                if fs::symlink_metadata(&target).is_ok() {
                    return Ok(CreateOutcome::AlreadyExists);
                }
                return Err(io_error(&e));
            }
            sync_dir(parent)?;
            self.meter.add_bytes_written(len);
            Ok(CreateOutcome::Created)
        })?;
        if outcome == CreateOutcome::AlreadyExists {
            self.meter.record_error();
        }
        Ok(outcome)
    }
}

/// The staged file, refusing bytes past the declared length so a source
/// that sends too much cannot fill the disk before the length check.
struct Capped {
    file: File,
    left: u64,
}

impl Write for Capped {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = bytes.len() as u64;
        if n > self.left {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "streamed body longer than its declared length",
            ));
        }
        let wrote = self.file.write(bytes)?;
        self.left = self.left.saturating_sub(wrote as u64);
        Ok(wrote)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
