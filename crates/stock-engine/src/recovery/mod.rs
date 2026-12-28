//! Peer recovery of a stock shard: a new copy (the target) gets the files
//! and operations of the primary (the source), with the steps and checks of
//! stock OpenSearch 3.10.0 (`indices/recovery/`). Sans-IO: these types
//! read and write the shard's directory and translog, and the caller moves
//! the messages ([spec](../../../../docs/specs/stock-peer-recovery/SPEC.md)).

pub mod files;
pub mod messages;
pub mod metadata;
pub mod source;
pub mod target;

pub use files::MultiFileWriter;
pub use messages::{
    FileChunk, FilesInfo, OpsBatch, SourceLimits, SourceResult, TargetLease, TargetStart,
};
pub use metadata::{
    RecoveryDiff, commit_metadata, last_commit_metadata, metadata_of, recovery_diff,
};
pub use source::RecoverySource;
pub use target::{RecoveryTarget, start_metadata, starting_seq_no};
