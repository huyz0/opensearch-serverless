//! The translog, ported from `org.opensearch.index.translog` (3.10.0): a
//! shard's write-ahead log of operations on local disk, in generations, in
//! the file format a stock node reads and writes.
//!
//! A directory holds `translog-<gen>.tlog` files (a [`TranslogHeader`],
//! then framed [`Operation`]s), a `translog-<gen>.ckp` [`Checkpoint`] for
//! each closed generation, and `translog.ckp`, the open generation's
//! checkpoint, rewritten on every sync. Bytes past a checkpoint's offset
//! were never synced and are never read.

mod checkpoint;
mod codec;
mod deletion;
mod disk;
mod error;
mod header;
mod operation;
mod reader;
mod recovery;
mod snapshot;
mod sync;
#[allow(clippy::module_inception)]
mod translog;
mod writer;

pub use checkpoint::{CHECKPOINT_FILE_SIZE, Checkpoint};
pub use deletion::DeletionPolicy;
pub use disk::{FsDisk, MemDisk, OpenMode, TranslogDisk, TranslogFile};
pub use error::TranslogError;
pub use header::TranslogHeader;
pub use operation::{DeleteOp, IndexOp, NoOp, Operation};
pub use recovery::{read_global_checkpoint, read_min_translog_generation};
pub use snapshot::Snapshot;
pub use sync::{TranslogId, TranslogSync};
pub use translog::{DEFAULT_BUFFER_SIZE, Translog};

/// `Translog.CHECKPOINT_FILE_NAME`: the open generation's checkpoint.
pub const CHECKPOINT_FILE_NAME: &str = "translog.ckp";

/// `Translog.getFilename`: `translog-<gen>.tlog`.
pub fn generation_file_name(generation: i64) -> String {
    format!("translog-{generation}.tlog")
}

/// `Translog.getCommitCheckpointFileName`: `translog-<gen>.ckp`.
pub fn checkpoint_file_name(generation: i64) -> String {
    format!("translog-{generation}.ckp")
}

/// `Translog.Location`: where an added operation's frame lies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Location {
    /// The generation.
    pub generation: i64,
    /// The frame's offset in the generation's file.
    pub offset: u64,
    /// The frame's length, size field included.
    pub size: u64,
}
