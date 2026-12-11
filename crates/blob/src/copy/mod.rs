//! The shard copy seam ([ADR 0900]): make extents of immutable blobs
//! present on local disk, and serve reads inside them locally.
//!
//! An extent ([`plan`]) is one contiguous run of a shard's bytes in one
//! blob, stored locally under [`local_key`] and recorded in [`Extents`].
//! [`ShardCopier`] is the plug; [`RelayCopier`] copies from any
//! [`crate::BlobStore`] (S3, or a peer's read-only store). [`LocalFirst`]
//! serves GETs inside held extents from the local store and sends
//! everything else to the remote, which stays the durable copy in the
//! hybrid mode.
//! [`Pace`] bounds the bytes a copy moves per second.
//!
//! [ADR 0900]: ../../../../docs/adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md

mod classes;
mod extent;
mod footer;
mod local_first;
mod local_only;
mod pace;
mod relay;

pub use classes::{BULK_FLOOR_PARTS, Class, ClassPace, TwoClassPace};
pub use extent::{Extents, Run, local_key, plan, plan_runs};
pub use footer::RunCheck;
#[cfg(any(test, feature = "emulator"))]
pub use footer::lucene_file;
pub use local_first::LocalFirst;
pub use local_only::LocalOnly;
pub use pace::{NoPace, Pace, PaceClock, RatePace, SystemClock};
pub use relay::{RangeSource, RelayCopier, SourcedCopier};

use crate::error::BlobResult;
use crate::fs::FsStore;

/// One extent to copy: `len` bytes from `offset` of an immutable blob, as
/// the commit manifest that names its files records them. Non-exhaustive
/// so a checksum can join them; make one with [`Blob::new`] (a whole blob
/// of known length) or [`Blob::extent`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Blob<'a> {
    /// The blob's key on the source.
    pub key: &'a str,
    /// Where the extent starts in the blob.
    pub offset: u64,
    /// The extent's length in bytes.
    pub len: u64,
    /// The lengths of the Lucene files that make up the extent, in order,
    /// each checked against its own footer as it is copied; empty copies
    /// the bytes unchecked (docs/specs/ebs-extent-checksums).
    pub files: &'a [u64],
}

impl<'a> Blob<'a> {
    /// The whole blob `key` of `len` bytes.
    #[must_use]
    pub const fn new(key: &'a str, len: u64) -> Self {
        Self {
            key,
            offset: 0,
            len,
            files: &[],
        }
    }

    /// The `len` bytes from `offset` of the blob `key`.
    #[must_use]
    pub const fn extent(key: &'a str, offset: u64, len: u64) -> Self {
        Self {
            key,
            offset,
            len,
            files: &[],
        }
    }

    /// The `len` bytes from `offset` of the blob `key`, made of Lucene
    /// files of these lengths, each checked as it is copied.
    #[must_use]
    pub const fn files(key: &'a str, offset: u64, len: u64, files: &'a [u64]) -> Self {
        Self {
            key,
            offset,
            len,
            files,
        }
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
    /// Copies each extent of `blobs` that `into` does not hold under its
    /// [`local_key`] with its length, streaming through `buf`. One held
    /// with another length is deleted and copied again. Stops at the first error; the blobs
    /// before it stay copied, and copying again resumes.
    ///
    /// # Errors
    ///
    /// The source's or the local store's error.
    fn copy(&self, blobs: &[Blob<'_>], into: &FsStore, buf: &mut [u8]) -> BlobResult<CopyReport>;
}
