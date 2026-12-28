//! `translog_ops`: a batch of operations the source sends the target past
//! the commit, and the target's local checkpoint after applying them.
//!
//! Ported from `RecoveryTranslogOperationsRequest.java` and
//! `RecoveryTranslogOperationsResponse.java` in
//! `server/src/main/java/org/opensearch/indices/recovery/` at 3.10.0.

use oss_transport::stream::{Input, Output};

use crate::Error;
use crate::recovery::RecoveryHeader;
use crate::replication::{Operation, RetentionLeases};
use crate::shard::ShardId;

const WHAT: &str = "a recovery translog operations request";

/// `RecoveryTranslogOperationsRequest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslogOperationsRequest {
    /// The parent task and request number.
    pub header: RecoveryHeader,
    /// The recovery's id on the target.
    pub recovery_id: i64,
    /// The shard.
    pub shard: ShardId,
    /// The operations, each framed by its size and checksum on the wire.
    pub operations: Vec<Operation>,
    /// How many operations the source replays in all, as far as known.
    pub total_translog_ops: i32,
    /// The primary's max seen auto-generated id timestamp.
    pub max_seen_auto_id_timestamp: i64,
    /// The primary's max seq no of updates or deletes.
    pub max_seq_no_of_updates_or_deletes: i64,
    /// The primary's retention leases.
    pub retention_leases: RetentionLeases,
    /// The primary's mapping version.
    pub mapping_version: i64,
}

impl TranslogOperationsRequest {
    /// `RecoveryTranslogOperationsRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads and [`Operation::read_framed`]; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let request = Self {
            header: RecoveryHeader::read(input)?,
            recovery_id: input.long(WHAT)?,
            shard: ShardId::read(input)?,
            operations: Operation::read_framed(input)?,
            total_translog_ops: input.vint(WHAT)?,
            max_seen_auto_id_timestamp: input.zlong(WHAT)?,
            max_seq_no_of_updates_or_deletes: input.zlong(WHAT)?,
            retention_leases: RetentionLeases::read(input)?,
            mapping_version: input.vlong(WHAT)?,
        };
        input.finish(WHAT)?;
        Ok(request)
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// As the parts' writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.header.write(out)?;
        out.long(self.recovery_id)?;
        self.shard.write(out)?;
        Operation::write_framed(&self.operations, out)?;
        out.vint(self.total_translog_ops)?;
        out.zlong(self.max_seen_auto_id_timestamp)?;
        out.zlong(self.max_seq_no_of_updates_or_deletes)?;
        self.retention_leases.write(out)?;
        out.vlong(self.mapping_version)?;
        Ok(())
    }
}

/// `RecoveryTranslogOperationsResponse`: the target's local checkpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TranslogOperationsResponse {
    /// The target's local checkpoint after the batch.
    pub local_checkpoint: i64,
}

impl TranslogOperationsResponse {
    /// `RecoveryTranslogOperationsResponse(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let local_checkpoint = input.zlong(WHAT)?;
        input.finish(WHAT)?;
        Ok(Self { local_checkpoint })
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.zlong(self.local_checkpoint)?;
        Ok(())
    }
}
