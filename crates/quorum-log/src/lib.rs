//! The replica of a node's quorum write log, for indices in the `ebs`
//! storage mode (ADR 0901, `docs/specs/ebs-quorum-log`).
//!
//! A replica holds the log frames of many writers in one segmented
//! journal with group fsync. Each writer's seal floor and highest epoch
//! are durable and never forgotten, so a deposed writer is refused after
//! a seal even across restarts; an incarnation id made with the journal
//! keeps a wiped or rebuilt replica from being counted for an older
//! fragment; and every answer waits until what it reports is synced.

mod codec;
mod compact;
mod counting;
mod decide;
mod disk;
mod error;
mod journal;
#[cfg(test)]
mod mem_disk;
mod replay;
mod replica;
mod state;
#[cfg(test)]
mod tests;

pub use codec::{MAX_FRAME, MAX_WRITER_NAME};
pub use counting::{CountingDisk, DiskCount, DiskCounts, EBS_IO_BYTES};
pub use decide::{
    HEADER_PREFIX_BYTES, MAX_ENTRIES, MAX_EPOCHS, MAX_LISTED, MAX_NUMBER, MAX_READ_BYTES,
    MAX_READ_ENTRIES, MAX_WRITERS, READ_ENTRY_OVERHEAD, ReadEnd, ReadRange, SEAL_ROOM,
};
pub use disk::{Disk, DiskFile, FsDisk};
pub use error::{OpenError, Refusal};
pub use journal::{MAX_JOURNAL_BYTES, MAX_STAGED, SEGMENT_BYTES};
pub use replica::{
    Append, HeldEpochs, Limits, MAX_RUN_BYTES, MAX_RUN_ENTRIES, QuorumReplica, ReadAnswer, Recover,
    Run, RunAnswer, Sealed, Stats,
};
