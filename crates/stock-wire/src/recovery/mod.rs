//! Peer recovery: the requests a recovering copy (the target) and the copy
//! it recovers from (the source, the primary) send each other, and their
//! answers.
//!
//! The target asks the source to start (`start_recovery`), or to pick up a
//! recovery cut by a network fault (`reestablish_recovery`). The source then
//! drives the target: the files it will send and those already there
//! (`filesInfo`), each file in chunks (`file_chunk`), the commit to keep
//! (`clean_files`), opening the engine (`prepare_translog`), the operations
//! past the commit (`translog_ops`), and the final checkpoint (`finalize`);
//! on a relocation, the primary's tracking state (`handoff_primary_context`).
//!
//! Ported from `server/src/main/java/org/opensearch/indices/recovery/` at
//! 3.10.0. Every answer but `start_recovery`'s, `reestablish_recovery`'s
//! (`RecoveryResponse`) and `translog_ops`'s
//! (`RecoveryTranslogOperationsResponse`) is `TransportResponse.Empty`: no
//! bytes.

pub mod handoff;
pub mod request;
pub mod response;
pub mod translog_ops;

use oss_transport::stream::{Input, Output, TaskId};

use crate::Error;

pub use handoff::{CheckpointState, HandoffPrimaryContextRequest, PrimaryContext, RawRouting};
pub use request::{
    CleanFilesRequest, FileChunkRequest, FilesInfoRequest, FinalizeRecoveryRequest,
    PrepareForTranslogRequest, ReestablishRecoveryRequest, StartRecoveryRequest,
};
pub use response::RecoveryResponse;
pub use translog_ops::{TranslogOperationsRequest, TranslogOperationsResponse};

/// The action names of peer recovery.
pub mod actions {
    /// Target to source: start (`PeerRecoverySourceService.Actions`).
    pub const START_RECOVERY: &str = "internal:index/shard/recovery/start_recovery";
    /// Target to source: resume after a network fault.
    pub const REESTABLISH_RECOVERY: &str = "internal:index/shard/recovery/reestablish_recovery";
    /// Source to target: the files (`PeerRecoveryTargetService.Actions`).
    pub const FILES_INFO: &str = "internal:index/shard/recovery/filesInfo";
    /// Source to target: one chunk of a file.
    pub const FILE_CHUNK: &str = "internal:index/shard/recovery/file_chunk";
    /// Source to target: the commit to keep.
    pub const CLEAN_FILES: &str = "internal:index/shard/recovery/clean_files";
    /// Source to target: operations past the commit.
    pub const TRANSLOG_OPS: &str = "internal:index/shard/recovery/translog_ops";
    /// Source to target: open the engine for operations.
    pub const PREPARE_TRANSLOG: &str = "internal:index/shard/recovery/prepare_translog";
    /// Source to target: the final global checkpoint.
    pub const FINALIZE: &str = "internal:index/shard/recovery/finalize";
    /// Source to target: the primary context, on a relocation.
    pub const HANDOFF_PRIMARY_CONTEXT: &str =
        "internal:index/shard/recovery/handoff_primary_context";

    /// Every peer recovery action, in the order a recovery uses them.
    pub const ALL: [&str; 9] = [
        START_RECOVERY,
        REESTABLISH_RECOVERY,
        FILES_INFO,
        FILE_CHUNK,
        CLEAN_FILES,
        PREPARE_TRANSLOG,
        TRANSLOG_OPS,
        FINALIZE,
        HANDOFF_PRIMARY_CONTEXT,
    ];
}

/// A recovery action's name, checked: any other `internal:index/shard/recovery/`
/// action (the segment replication and remote store ones among them) is
/// refused by name.
///
/// # Errors
///
/// [`Error::Unsupported`] naming an action not in [`actions::ALL`].
pub fn action(name: &str) -> Result<&'static str, Error> {
    actions::ALL
        .iter()
        .find(|known| **known == name)
        .copied()
        .ok_or_else(|| Error::unsupported("a recovery action", name))
}

/// `RecoveryTransportRequest`'s fields: the parent task and the sequence
/// number the source gives each request it sends, so a target applies a
/// request resent after a fault only once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryHeader {
    /// The parent task.
    pub parent: TaskId,
    /// The request's number in this recovery.
    pub request_seq_no: i64,
}

impl RecoveryHeader {
    /// `RecoveryTransportRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        Ok(Self {
            parent: TaskId::read(input)?,
            request_seq_no: input.long("a recovery request")?,
        })
    }

    /// `RecoveryTransportRequest.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.parent.write(out)?;
        out.long(self.request_seq_no)?;
        Ok(())
    }
}
