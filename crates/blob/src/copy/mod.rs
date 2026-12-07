//! The shard copy seam ([ADR 0900]): make a list of immutable
//! blobs present on local disk, and serve reads of copied blobs locally.
//!
//! [`ShardCopier`] is the plug; [`RelayCopier`] copies from any
//! [`crate::BlobStore`] (S3, or a peer's read-only store). [`LocalFirst`]
//! serves GETs of copied keys from the local store and sends everything
//! else to the remote, which stays the durable copy in the hybrid mode.
//! [`Pace`] bounds the bytes a copy moves per second.
//!
//! [ADR 0900]: ../../../../docs/adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md

mod local_first;
mod pace;
mod relay;

pub use local_first::LocalFirst;
pub use pace::{NoPace, Pace, PaceClock, RatePace, SystemClock};
pub use relay::RelayCopier;

use crate::error::BlobResult;
use crate::fs::FsStore;

/// One immutable blob to copy: its key and its length, as the commit
/// manifest that names it records. Non-exhaustive so a checksum can join
/// them; make one with [`Blob::new`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Blob<'a> {
    /// The blob's key, the same on the source and locally.
    pub key: &'a str,
    /// Its length in bytes.
    pub len: u64,
}

impl<'a> Blob<'a> {
    /// The blob `key` of `len` bytes.
    #[must_use]
    pub const fn new(key: &'a str, len: u64) -> Self {
        Self { key, len }
    }
}

/// What a copy did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct CopyReport {
    /// Blobs copied now.
    pub copied: usize,
    /// Bytes copied now.
    pub bytes: u64,
    /// Blobs already local with the right length, left alone.
    pub present: usize,
}

/// Makes immutable blobs present in a local store.
pub trait ShardCopier: Send + Sync {
    /// Copies each blob of `blobs` that `into` does not hold with its
    /// length, streaming through `buf`. A blob held with another length is
    /// deleted and copied again. Stops at the first error; the blobs
    /// before it stay copied, and copying again resumes.
    ///
    /// # Errors
    ///
    /// The source's or the local store's error.
    fn copy(&self, blobs: &[Blob<'_>], into: &FsStore, buf: &mut [u8]) -> BlobResult<CopyReport>;
}
