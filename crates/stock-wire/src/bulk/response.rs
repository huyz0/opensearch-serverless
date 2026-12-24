//! What a shard bulk answers: `BulkShardResponse` and its
//! `BulkItemResponse`s, each a document write result or a failure.
//!
//! Ported from `server/src/main/java/org/opensearch/action/bulk/BulkShardResponse.java`,
//! `BulkItemResponse.java` (the thin form, and `Failure`),
//! `action/DocWriteResponse.java`, `index/IndexResponse.java`,
//! `delete/DeleteResponse.java` and `update/UpdateResponse.java` at 3.10.0.

use oss_transport::stream::{Input, Output};

use crate::Error;
use crate::bulk::item::OP_TYPES;
use crate::bulk::replication::ShardInfo;
use crate::common::read_enum_byte;
use crate::exception::WireException;
use crate::get::GetResult;
use crate::shard::ShardId;

/// Which `DocWriteResponse` an item answers with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseKind {
    /// Type 0, `IndexResponse`.
    Index,
    /// Type 1, `DeleteResponse`.
    Delete,
    /// Type 3, `UpdateResponse`.
    Update,
}

/// A `DocWriteResponse` in its thin form.
#[derive(Debug, Clone, PartialEq)]
pub struct DocWriteResponse {
    /// Which response it is.
    pub kind: ResponseKind,
    /// The copies the write reached.
    pub shard_info: ShardInfo,
    /// The document id.
    pub id: String,
    /// The version.
    pub version: i64,
    /// The sequence number.
    pub seq_no: i64,
    /// The primary term.
    pub primary_term: i64,
    /// Whether the write forced a refresh.
    pub forced_refresh: bool,
    /// `Result` code: 0 created, 1 updated, 2 deleted, 3 not found, 4 noop.
    pub result: u8,
    /// An update's document, when asked for.
    pub get: Option<GetResult>,
}

/// `BulkItemResponse.Failure`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemFailure {
    /// The index.
    pub index: String,
    /// The document id.
    pub id: Option<String>,
    /// Why.
    pub cause: WireException,
    /// The sequence number, or -2.
    pub seq_no: i64,
    /// The primary term, or 0.
    pub term: i64,
    /// Whether the item was aborted.
    pub aborted: bool,
    /// `FailureSource`: 0 unknown, 1 pipeline, 2 validation, 3 write
    /// processing.
    pub source: u8,
}

/// `BulkItemResponse`.
#[derive(Debug, Clone, PartialEq)]
pub struct BulkItemResponse {
    /// The item's position in the bulk.
    pub id: i32,
    /// `OpType` id.
    pub op_type: u8,
    /// The write's result, if there is one.
    pub response: Option<DocWriteResponse>,
    /// The failure, if it failed.
    pub failure: Option<ItemFailure>,
}

impl BulkItemResponse {
    /// `BulkItemResponse(shardId, in)`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for an unknown op type, response type, result
    /// code or failure source.
    pub fn read_thin(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "a bulk item response";
        let id = input.vint(what)?;
        let op_type = read_enum_byte(input, "an op type", OP_TYPES)?;
        let kind = match read_enum_byte(input, "a bulk item response type", 4)? {
            0 => Some(ResponseKind::Index),
            1 => Some(ResponseKind::Delete),
            2 => None,
            _ => Some(ResponseKind::Update),
        };
        let response = match kind {
            None => None,
            Some(kind) => Some(read_response(input, kind)?),
        };
        let failure = if input.bool(what)? {
            Some(ItemFailure {
                index: input.string(what)?,
                id: input.optional_string(what)?,
                cause: WireException::read(input)?,
                seq_no: input.zlong(what)?,
                term: input.vlong(what)?,
                aborted: input.bool(what)?,
                source: read_enum_byte(input, "a failure source", 4)?,
            })
        } else {
            None
        };
        Ok(Self {
            id,
            op_type,
            response,
            failure,
        })
    }

    /// `BulkItemResponse.writeThin`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write_thin(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.vint(self.id)?;
        out.byte(self.op_type)?;
        match &self.response {
            None => out.byte(2)?,
            Some(response) => write_response(out, response)?,
        }
        match &self.failure {
            None => out.bool(false)?,
            Some(failure) => {
                out.bool(true)?;
                out.string(&failure.index)?;
                out.optional_string(failure.id.as_deref())?;
                failure.cause.write(out)?;
                out.zlong(failure.seq_no)?;
                out.vlong(failure.term)?;
                out.bool(failure.aborted)?;
                out.byte(failure.source)?;
            }
        }
        Ok(())
    }
}

fn read_response(input: &mut Input<'_>, kind: ResponseKind) -> Result<DocWriteResponse, Error> {
    let what = "a document write response";
    let shard_info = ShardInfo::read(input)?;
    let id = input.string(what)?;
    let version = input.zlong(what)?;
    let seq_no = input.zlong(what)?;
    let primary_term = input.vlong(what)?;
    let forced_refresh = input.bool(what)?;
    let result = read_enum_byte(input, "a document write result", 5)?;
    let get = if kind == ResponseKind::Update && input.bool(what)? {
        Some(GetResult::read(input)?)
    } else {
        None
    };
    Ok(DocWriteResponse {
        kind,
        shard_info,
        id,
        version,
        seq_no,
        primary_term,
        forced_refresh,
        result,
        get,
    })
}

fn write_response(out: &mut Output<'_>, response: &DocWriteResponse) -> Result<(), Error> {
    out.byte(match response.kind {
        ResponseKind::Index => 0,
        ResponseKind::Delete => 1,
        ResponseKind::Update => 3,
    })?;
    response.shard_info.write(out)?;
    out.string(&response.id)?;
    out.zlong(response.version)?;
    out.zlong(response.seq_no)?;
    out.vlong(response.primary_term)?;
    out.bool(response.forced_refresh)?;
    out.byte(response.result)?;
    if response.kind == ResponseKind::Update {
        match &response.get {
            None => out.bool(false)?,
            Some(get) => {
                out.bool(true)?;
                get.write(out)?;
            }
        }
    }
    Ok(())
}

/// `BulkShardResponse`.
#[derive(Debug, Clone, PartialEq)]
pub struct BulkShardResponse {
    /// The copies the bulk reached.
    pub shard_info: ShardInfo,
    /// The shard.
    pub shard: ShardId,
    /// One response an item.
    pub items: Vec<BulkItemResponse>,
    /// The node's write service time EWMA, in nanoseconds.
    pub service_time_ewma_nanos: i64,
    /// The node's write queue size.
    pub node_queue_size: i32,
}

impl BulkShardResponse {
    /// `BulkShardResponse(StreamInput)` at 3.10.0 (past 3.6.0, so the
    /// EWMA and queue size are read).
    ///
    /// # Errors
    ///
    /// As [`BulkItemResponse::read_thin`].
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "a bulk shard response";
        let shard_info = ShardInfo::read(input)?;
        let shard = ShardId::read(input)?;
        // ALLOC: an item takes at least 4 bytes; the count is checked against the bytes left.
        let count = input.count(4, what)?;
        let mut items = Vec::with_capacity(count);
        for _ in 0..count {
            items.push(BulkItemResponse::read_thin(input)?);
        }
        Ok(Self {
            shard_info,
            shard,
            items,
            service_time_ewma_nanos: input.long(what)?,
            node_queue_size: input.int(what)?,
        })
    }

    /// `BulkShardResponse.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.shard_info.write(out)?;
        self.shard.write(out)?;
        out.count(self.items.len())?;
        self.items
            .iter()
            .try_for_each(|item| item.write_thin(out))?;
        out.long(self.service_time_ewma_nanos)?;
        out.int(self.node_queue_size)?;
        Ok(())
    }
}
