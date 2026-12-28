//! The peer recovery requests that carry no operations and no primary
//! context.
//!
//! Ported from `StartRecoveryRequest.java`, `ReestablishRecoveryRequest.java`,
//! `RecoveryFilesInfoRequest.java`, `FileChunkRequest.java`,
//! `RecoveryCleanFilesRequest.java`, `RecoveryPrepareForTranslogOperationsRequest.java`
//! and `RecoveryFinalizeRecoveryRequest.java` in
//! `server/src/main/java/org/opensearch/indices/recovery/` at 3.10.0. Each
//! read takes the whole message: bytes left over are refused.

use oss_transport::node::DiscoveryNode;
use oss_transport::stream::{Input, Output, TaskId};

use crate::Error;
use crate::common::preallocated;
use crate::gateway::MetadataSnapshot;
use crate::recovery::RecoveryHeader;
use crate::shard::ShardId;

const WHAT: &str = "a recovery request";

/// `StartRecoveryRequest`: the target asks the source to recover a copy,
/// naming the commit it already holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartRecoveryRequest {
    /// The parent task.
    pub parent: TaskId,
    /// The recovery's id on the target.
    pub recovery_id: i64,
    /// The shard.
    pub shard: ShardId,
    /// The target copy's allocation id.
    pub target_allocation_id: String,
    /// The node recovered from.
    pub source_node: DiscoveryNode,
    /// The node recovering.
    pub target_node: DiscoveryNode,
    /// The files the target already holds; empty for none.
    pub metadata: MetadataSnapshot,
    /// Whether this is a primary relocating.
    pub primary_relocation: bool,
    /// The first seq no the target needs as operations; `-2` (unassigned)
    /// for a file-based recovery.
    pub starting_seq_no: i64,
}

impl StartRecoveryRequest {
    /// `StartRecoveryRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let request = Self {
            parent: TaskId::read(input)?,
            recovery_id: input.long(WHAT)?,
            shard: ShardId::read(input)?,
            target_allocation_id: input.string(WHAT)?,
            source_node: DiscoveryNode::read(input)?,
            target_node: DiscoveryNode::read(input)?,
            metadata: MetadataSnapshot::read(input)?,
            primary_relocation: input.bool(WHAT)?,
            starting_seq_no: input.long(WHAT)?,
        };
        input.finish(WHAT)?;
        Ok(request)
    }

    /// `writeTo`; the nodes with their attributes.
    ///
    /// # Errors
    ///
    /// As the parts' writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.parent.write(out)?;
        out.long(self.recovery_id)?;
        self.shard.write(out)?;
        out.string(&self.target_allocation_id)?;
        self.source_node.write(out, true)?;
        self.target_node.write(out, true)?;
        self.metadata.write(out)?;
        out.bool(self.primary_relocation)?;
        out.long(self.starting_seq_no)?;
        Ok(())
    }
}

/// `ReestablishRecoveryRequest`: the target asks the source to go on with a
/// recovery a network fault cut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReestablishRecoveryRequest {
    /// The parent task.
    pub parent: TaskId,
    /// The recovery's id on the target.
    pub recovery_id: i64,
    /// The shard.
    pub shard: ShardId,
    /// The target copy's allocation id.
    pub target_allocation_id: String,
}

impl ReestablishRecoveryRequest {
    /// `ReestablishRecoveryRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let request = Self {
            parent: TaskId::read(input)?,
            recovery_id: input.long(WHAT)?,
            shard: ShardId::read(input)?,
            target_allocation_id: input.string(WHAT)?,
        };
        input.finish(WHAT)?;
        Ok(request)
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.parent.write(out)?;
        out.long(self.recovery_id)?;
        self.shard.write(out)?;
        out.string(&self.target_allocation_id)?;
        Ok(())
    }
}

/// `RecoveryFilesInfoRequest`: the files the source will send, and those
/// the target already holds, with their lengths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilesInfoRequest {
    /// The parent task and request number.
    pub header: RecoveryHeader,
    /// The recovery's id on the target.
    pub recovery_id: i64,
    /// The shard.
    pub shard: ShardId,
    /// The files to be sent.
    pub file_names: Vec<String>,
    /// Their lengths, in the same order (a list of its own on the wire).
    pub file_sizes: Vec<i64>,
    /// The files the target holds already.
    pub existing_file_names: Vec<String>,
    /// Their lengths.
    pub existing_file_sizes: Vec<i64>,
    /// How many operations the source will replay, as far as known.
    pub total_translog_ops: i32,
}

impl FilesInfoRequest {
    /// `RecoveryFilesInfoRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let request = Self {
            header: RecoveryHeader::read(input)?,
            recovery_id: input.long(WHAT)?,
            shard: ShardId::read(input)?,
            file_names: read_strings(input)?,
            file_sizes: read_vlongs(input)?,
            existing_file_names: read_strings(input)?,
            existing_file_sizes: read_vlongs(input)?,
            total_translog_ops: input.vint(WHAT)?,
        };
        input.finish(WHAT)?;
        Ok(request)
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit; a negative length.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.header.write(out)?;
        out.long(self.recovery_id)?;
        self.shard.write(out)?;
        write_strings(&self.file_names, out)?;
        write_vlongs(&self.file_sizes, out)?;
        write_strings(&self.existing_file_names, out)?;
        write_vlongs(&self.existing_file_sizes, out)?;
        out.vint(self.total_translog_ops)?;
        Ok(())
    }
}

/// `FileChunkRequest`: one piece of a file the source sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChunkRequest {
    /// The parent task and request number.
    pub header: RecoveryHeader,
    /// The recovery's id on the target.
    pub recovery_id: i64,
    /// The shard.
    pub shard: ShardId,
    /// The file's name.
    pub name: String,
    /// Where in the file the chunk starts.
    pub position: i64,
    /// The whole file's length.
    pub length: i64,
    /// The file's checksum, as Lucene's footer writes it in base 36.
    pub checksum: String,
    /// The chunk's bytes.
    pub content: Vec<u8>,
    /// The Lucene version that wrote the file (`10.6.0`).
    pub written_by: String,
    /// Whether this is the file's last chunk.
    pub last_chunk: bool,
    /// How many operations the source will replay, as far as known.
    pub total_translog_ops: i32,
    /// How long the source waited on its rate limit, in nanoseconds.
    pub source_throttle_nanos: i64,
}

impl FileChunkRequest {
    /// `FileChunkRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let header = RecoveryHeader::read(input)?;
        let recovery_id = input.long(WHAT)?;
        let shard = ShardId::read(input)?;
        let name = input.string(WHAT)?;
        let position = input.vlong(WHAT)?;
        let length = input.vlong(WHAT)?;
        let checksum = input.string(WHAT)?;
        // ALLOC: the chunk's bytes, already present in the input.
        let content = input.bytes_reference(WHAT)?.to_vec();
        let request = Self {
            header,
            recovery_id,
            shard,
            name,
            position,
            length,
            checksum,
            content,
            written_by: input.string(WHAT)?,
            last_chunk: input.bool(WHAT)?,
            total_translog_ops: input.vint(WHAT)?,
            source_throttle_nanos: input.long(WHAT)?,
        };
        input.finish(WHAT)?;
        Ok(request)
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit; a negative position or length.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.header.write(out)?;
        out.long(self.recovery_id)?;
        self.shard.write(out)?;
        out.string(&self.name)?;
        out.vlong(self.position)?;
        out.vlong(self.length)?;
        out.string(&self.checksum)?;
        out.bytes_reference(&self.content)?;
        out.string(&self.written_by)?;
        out.bool(self.last_chunk)?;
        out.vint(self.total_translog_ops)?;
        out.long(self.source_throttle_nanos)?;
        Ok(())
    }
}

/// `RecoveryCleanFilesRequest`: the commit the target keeps; every other
/// file is deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanFilesRequest {
    /// The parent task and request number.
    pub header: RecoveryHeader,
    /// The recovery's id on the target.
    pub recovery_id: i64,
    /// The shard.
    pub shard: ShardId,
    /// The source's commit.
    pub snapshot: MetadataSnapshot,
    /// How many operations the source will replay, as far as known.
    pub total_translog_ops: i32,
    /// The source's global checkpoint.
    pub global_checkpoint: i64,
}

impl CleanFilesRequest {
    /// `RecoveryCleanFilesRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let request = Self {
            header: RecoveryHeader::read(input)?,
            recovery_id: input.long(WHAT)?,
            shard: ShardId::read(input)?,
            snapshot: MetadataSnapshot::read(input)?,
            total_translog_ops: input.vint(WHAT)?,
            global_checkpoint: input.zlong(WHAT)?,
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
        self.snapshot.write(out)?;
        out.vint(self.total_translog_ops)?;
        out.zlong(self.global_checkpoint)?;
        Ok(())
    }
}

/// `RecoveryPrepareForTranslogOperationsRequest`: the target opens its
/// engine to take operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrepareForTranslogRequest {
    /// The parent task and request number.
    pub header: RecoveryHeader,
    /// The recovery's id on the target.
    pub recovery_id: i64,
    /// The shard.
    pub shard: ShardId,
    /// How many operations the source will replay, as far as known.
    pub total_translog_ops: i32,
}

impl PrepareForTranslogRequest {
    /// `RecoveryPrepareForTranslogOperationsRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let request = Self {
            header: RecoveryHeader::read(input)?,
            recovery_id: input.long(WHAT)?,
            shard: ShardId::read(input)?,
            total_translog_ops: input.vint(WHAT)?,
        };
        input.finish(WHAT)?;
        Ok(request)
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.header.write(out)?;
        out.long(self.recovery_id)?;
        self.shard.write(out)?;
        out.vint(self.total_translog_ops)?;
        Ok(())
    }
}

/// `RecoveryFinalizeRecoveryRequest`: the source's global checkpoint, and
/// the seq no above which the target trims its translog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinalizeRecoveryRequest {
    /// The parent task and request number.
    pub header: RecoveryHeader,
    /// The recovery's id on the target.
    pub recovery_id: i64,
    /// The shard.
    pub shard: ShardId,
    /// The source's global checkpoint.
    pub global_checkpoint: i64,
    /// Operations above it are trimmed; `-2` (unassigned) for none.
    pub trim_above_seq_no: i64,
}

impl FinalizeRecoveryRequest {
    /// `RecoveryFinalizeRecoveryRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let request = Self {
            header: RecoveryHeader::read(input)?,
            recovery_id: input.long(WHAT)?,
            shard: ShardId::read(input)?,
            global_checkpoint: input.zlong(WHAT)?,
            trim_above_seq_no: input.zlong(WHAT)?,
        };
        input.finish(WHAT)?;
        Ok(request)
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.header.write(out)?;
        out.long(self.recovery_id)?;
        self.shard.write(out)?;
        out.zlong(self.global_checkpoint)?;
        out.zlong(self.trim_above_seq_no)?;
        Ok(())
    }
}

/// `readStringList`: a count, then the strings.
pub(crate) fn read_strings(input: &mut Input<'_>) -> Result<Vec<String>, Error> {
    let count = input.count(1, WHAT)?;
    let mut values = preallocated(count);
    for _ in 0..count {
        // ALLOC: one string per byte left at most, checked by `count`.
        values.push(input.string(WHAT)?);
    }
    Ok(values)
}

/// `writeStringCollection`.
pub(crate) fn write_strings(values: &[String], out: &mut Output<'_>) -> Result<(), Error> {
    out.count(values.len())?;
    for value in values {
        out.string(value)?;
    }
    Ok(())
}

/// `readList(StreamInput::readVLong)`.
pub(crate) fn read_vlongs(input: &mut Input<'_>) -> Result<Vec<i64>, Error> {
    let count = input.count(1, WHAT)?;
    let mut values = preallocated(count);
    for _ in 0..count {
        // ALLOC: one value per byte left at most, checked by `count`.
        values.push(input.vlong(WHAT)?);
    }
    Ok(values)
}

/// `writeCollection(StreamOutput::writeVLong)`.
pub(crate) fn write_vlongs(values: &[i64], out: &mut Output<'_>) -> Result<(), Error> {
    out.count(values.len())?;
    for value in values {
        out.vlong(*value)?;
    }
    Ok(())
}
