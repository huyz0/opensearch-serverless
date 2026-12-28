//! What a recovery source decides and sends, as plain values: its limits,
//! what the target's start request says, and the content of the
//! `filesInfo`, `file_chunk` and `translog_ops` requests and of the start
//! request's answer. The node maps them to and from the wire types.

use oss_stock_wire::gateway::store::{MetadataSnapshot, StoreFileMetadata};

use crate::translog::Operation;

/// How much a recovery source sends at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceLimits {
    /// The largest file chunk, and the size an operation batch closes at
    /// (`indices.recovery.chunk_size`, 512 KiB by default).
    pub chunk_size: usize,
    /// File chunks sent and not acknowledged
    /// (`indices.recovery.max_concurrent_file_chunks`, 2 by default).
    pub max_concurrent_file_chunks: usize,
    /// Operation batches sent and not acknowledged
    /// (`indices.recovery.max_concurrent_operations`, 1 by default).
    pub max_concurrent_operations: usize,
}

impl Default for SourceLimits {
    fn default() -> Self {
        Self {
            chunk_size: 512 * 1024,
            max_concurrent_file_chunks: 2,
            max_concurrent_operations: 1,
        }
    }
}

/// What the target's start request says of it.
#[derive(Debug, Clone, Copy)]
pub struct TargetStart<'a> {
    /// Its last commit's files (empty for a new copy).
    pub metadata: &'a MetadataSnapshot,
    /// The sequence number it asks to start from, or unassigned.
    pub starting_seq_no: i64,
}

/// The target's peer-recovery retention lease on the caller's tracker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetLease {
    /// The index uses no retention leases for peer recovery.
    NotUsed,
    /// Leases are used and the target has none.
    Missing,
    /// The target's lease retains operations from this sequence number.
    Retaining(i64),
}

/// `RecoveryFilesInfoRequest`'s content.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilesInfo {
    /// Files the target gets.
    pub names: Vec<String>,
    /// Their sizes.
    pub sizes: Vec<i64>,
    /// Files the target has the same already.
    pub existing_names: Vec<String>,
    /// Their sizes.
    pub existing_sizes: Vec<i64>,
}

/// One `file_chunk` request's content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChunk {
    /// The file.
    pub md: StoreFileMetadata,
    /// Where the chunk starts.
    pub position: u64,
    /// The bytes, at most the chunk size.
    pub content: Vec<u8>,
    /// The file's last chunk.
    pub last: bool,
}

/// One `translog_ops` request's content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpsBatch {
    /// The operations.
    pub operations: Vec<Operation>,
    /// How many operations the operation step counts.
    pub total_operations: i32,
    /// The primary's auto-generated id timestamp.
    pub max_seen_auto_id_timestamp: i64,
    /// The highest sequence number of an update or delete on the primary
    /// (`maxSeqNoOfUpdatesOrDeletes`): a Java replica indexes an operation
    /// above it as an append.
    pub max_seq_no_of_updates_or_deletes: i64,
}

/// What a recovery did, for the start request's answer (`RecoveryResponse`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceResult {
    /// The files sent and those the target kept.
    pub files: FilesInfo,
    /// Bytes sent and kept.
    pub total_size: i64,
    /// Bytes the target had already.
    pub existing_total_size: i64,
    /// Operations sent.
    pub sent_operations: i32,
}
