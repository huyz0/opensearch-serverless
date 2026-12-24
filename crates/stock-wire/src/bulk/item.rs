//! The write requests inside a shard bulk: index, delete and update, in
//! the thin form a `BulkItemRequest` carries them.
//!
//! Ported from `server/src/main/java/org/opensearch/action/DocWriteRequest.java`
//! (`readDocumentRequest`, `writeDocumentRequestThin`), `index/IndexRequest.java`,
//! `delete/DeleteRequest.java`, `update/UpdateRequest.java`,
//! `support/single/instance/InstanceShardOperationRequest.java` and
//! `script/Script.java` at 3.10.0.

use oss_transport::stream::{Input, Output, TaskId};

use crate::bulk::replication::{RefreshPolicy, ReplicationHeader};
use crate::common::{FetchSource, TimeValue, read_enum_byte};
use crate::{Error, GenericValue};

/// `VersionType`'s wire values: 0 internal, 1 external, 2 external_gte.
pub const VERSION_TYPES: u8 = 3;
/// `DocWriteRequest.OpType`'s ids: 0 index, 1 create, 2 update, 3 delete.
pub const OP_TYPES: u8 = 4;

/// A write request as `DocWriteRequest.readDocumentRequest` reads it.
#[derive(Debug, Clone, PartialEq)]
pub enum DocWriteRequest {
    /// Type 0.
    Index(IndexRequest),
    /// Type 1.
    Delete(DeleteRequest),
    /// Type 2.
    Update(Box<UpdateRequest>),
}

impl DocWriteRequest {
    /// `readDocumentRequest(shardId, in)` with a shard id: the thin form.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for a type byte past update.
    pub fn read_thin(input: &mut Input<'_>) -> Result<Self, Error> {
        Ok(
            match read_enum_byte(input, "a document write request type", 3)? {
                0 => Self::Index(IndexRequest::read_thin(input)?),
                1 => Self::Delete(DeleteRequest::read_thin(input)?),
                _ => Self::Update(Box::new(UpdateRequest::read_thin(input)?)),
            },
        )
    }

    /// `writeDocumentRequestThin`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write_thin(&self, out: &mut Output<'_>) -> Result<(), Error> {
        match self {
            Self::Index(request) => {
                out.byte(0)?;
                request.write(out)
            }
            Self::Delete(request) => {
                out.byte(1)?;
                request.write(out)
            }
            Self::Update(request) => {
                out.byte(2)?;
                request.write(out)
            }
        }
    }
}

/// `IndexRequest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexRequest {
    /// The replication fields.
    pub header: ReplicationHeader,
    /// `ReplicatedWriteRequest`'s refresh policy.
    pub refresh: RefreshPolicy,
    /// The document id, if given.
    pub id: Option<String>,
    /// The routing.
    pub routing: Option<String>,
    /// The source bytes, in `content_type`.
    pub source: Vec<u8>,
    /// `OpType` id: 0 index, 1 create.
    pub op_type: u8,
    /// The version.
    pub version: i64,
    /// `VersionType` value.
    pub version_type: u8,
    /// The ingest pipeline.
    pub pipeline: Option<String>,
    /// The final ingest pipeline.
    pub final_pipeline: Option<String>,
    /// The system ingest pipeline.
    pub system_ingest_pipeline: Option<String>,
    /// Whether the pipeline was resolved.
    pub pipeline_resolved: bool,
    /// Whether this is a retry.
    pub is_retry: bool,
    /// The auto-generated id's timestamp, or -1.
    pub auto_generated_timestamp: i64,
    /// The source's media type string (`application/json; charset=UTF-8`).
    pub content_type: Option<String>,
    /// `if_seq_no`.
    pub if_seq_no: i64,
    /// `if_primary_term`.
    pub if_primary_term: i64,
    /// `require_alias`.
    pub require_alias: bool,
}

impl IndexRequest {
    /// `IndexRequest(shardId, in)`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for extra field values (`ExtraFieldValues`,
    /// experimental and not ported) or an unknown op or version type.
    pub fn read_thin(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "an index request";
        let header = ReplicationHeader::read(input, true)?;
        let refresh = RefreshPolicy::read(input)?;
        let id = input.optional_string(what)?;
        let routing = input.optional_string(what)?;
        // ALLOC: the source, bounded by the frame it arrived in.
        let source = input.bytes_reference(what)?.to_vec();
        if input.bool(what)? {
            return Err(Error::unsupported(what, "extra field values"));
        }
        let op_type = read_enum_byte(input, "an op type", OP_TYPES)?;
        let version = input.long(what)?;
        let version_type = read_enum_byte(input, "a version type", VERSION_TYPES)?;
        Ok(Self {
            header,
            refresh,
            id,
            routing,
            source,
            op_type,
            version,
            version_type,
            pipeline: input.optional_string(what)?,
            final_pipeline: input.optional_string(what)?,
            system_ingest_pipeline: input.optional_string(what)?,
            pipeline_resolved: input.bool(what)?,
            is_retry: input.bool(what)?,
            auto_generated_timestamp: input.long(what)?,
            content_type: if input.bool(what)? {
                Some(input.string(what)?)
            } else {
                None
            },
            if_seq_no: input.zlong(what)?,
            if_primary_term: input.vlong(what)?,
            require_alias: input.bool(what)?,
        })
    }

    /// `IndexRequest.writeThin`, or `writeTo` when the header is full.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.header.write(out)?;
        self.refresh.write(out)?;
        out.optional_string(self.id.as_deref())?;
        out.optional_string(self.routing.as_deref())?;
        out.bytes_reference(&self.source)?;
        out.bool(false)?;
        out.byte(self.op_type)?;
        out.long(self.version)?;
        out.byte(self.version_type)?;
        out.optional_string(self.pipeline.as_deref())?;
        out.optional_string(self.final_pipeline.as_deref())?;
        out.optional_string(self.system_ingest_pipeline.as_deref())?;
        out.bool(self.pipeline_resolved)?;
        out.bool(self.is_retry)?;
        out.long(self.auto_generated_timestamp)?;
        match &self.content_type {
            None => out.bool(false)?,
            Some(media) => {
                out.bool(true)?;
                out.string(media)?;
            }
        }
        out.zlong(self.if_seq_no)?;
        out.vlong(self.if_primary_term)?;
        out.bool(self.require_alias)?;
        Ok(())
    }
}

/// `DeleteRequest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteRequest {
    /// The replication fields.
    pub header: ReplicationHeader,
    /// The refresh policy.
    pub refresh: RefreshPolicy,
    /// The document id.
    pub id: String,
    /// The routing.
    pub routing: Option<String>,
    /// The version.
    pub version: i64,
    /// `VersionType` value.
    pub version_type: u8,
    /// `if_seq_no`.
    pub if_seq_no: i64,
    /// `if_primary_term`.
    pub if_primary_term: i64,
}

impl DeleteRequest {
    /// `DeleteRequest(shardId, in)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; an unknown version type is refused.
    pub fn read_thin(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "a delete request";
        Ok(Self {
            header: ReplicationHeader::read(input, true)?,
            refresh: RefreshPolicy::read(input)?,
            id: input.string(what)?,
            routing: input.optional_string(what)?,
            version: input.long(what)?,
            version_type: read_enum_byte(input, "a version type", VERSION_TYPES)?,
            if_seq_no: input.zlong(what)?,
            if_primary_term: input.vlong(what)?,
        })
    }

    /// `DeleteRequest.writeThin`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.header.write(out)?;
        self.refresh.write(out)?;
        out.string(&self.id)?;
        out.optional_string(self.routing.as_deref())?;
        out.long(self.version)?;
        out.byte(self.version_type)?;
        out.zlong(self.if_seq_no)?;
        out.vlong(self.if_primary_term)?;
        Ok(())
    }
}

/// A script: inline source or a stored script's id.
#[derive(Debug, Clone, PartialEq)]
pub struct Script {
    /// `ScriptType` id: 0 inline, 1 stored.
    pub script_type: i32,
    /// The language, for an inline script.
    pub lang: Option<String>,
    /// The source, or the stored script's id.
    pub id_or_code: String,
    /// The options, a generic map.
    pub options: GenericValue,
    /// The params, a generic map.
    pub params: GenericValue,
}

impl Script {
    /// `Script(StreamInput)`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for a script type past stored.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "a script";
        let script_type = input.vint(what)?;
        if !(0..=1).contains(&script_type) {
            return Err(Error::unsupported("a script type", script_type.to_string()));
        }
        Ok(Self {
            script_type,
            lang: input.optional_string(what)?,
            id_or_code: input.string(what)?,
            options: GenericValue::read(input)?,
            params: GenericValue::read(input)?,
        })
    }

    /// `Script.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.vint(self.script_type)?;
        out.optional_string(self.lang.as_deref())?;
        out.string(&self.id_or_code)?;
        self.options.write(out)?;
        self.params.write(out)
    }
}

/// `UpdateRequest` in its thin form.
#[derive(Debug, Clone, PartialEq)]
pub struct UpdateRequest {
    /// The parent task.
    pub parent: TaskId,
    /// The index, or `None` for the bulk shard's own.
    pub index: Option<String>,
    /// The timeout.
    pub timeout: TimeValue,
    /// The concrete index, once resolved.
    pub concrete_index: Option<String>,
    /// `ActiveShardCount`.
    pub wait_for_active_shards: i32,
    /// The document id.
    pub id: String,
    /// The routing.
    pub routing: Option<String>,
    /// The script, if any.
    pub script: Option<Script>,
    /// `retry_on_conflict`.
    pub retry_on_conflict: i32,
    /// The refresh policy.
    pub refresh: RefreshPolicy,
    /// The partial document.
    pub doc: Option<IndexRequest>,
    /// What source to return.
    pub fetch_source: Option<FetchSource>,
    /// The upsert document.
    pub upsert: Option<IndexRequest>,
    /// `doc_as_upsert`.
    pub doc_as_upsert: bool,
    /// `if_seq_no`.
    pub if_seq_no: i64,
    /// `if_primary_term`.
    pub if_primary_term: i64,
    /// `detect_noop`.
    pub detect_noop: bool,
    /// `scripted_upsert`.
    pub scripted_upsert: bool,
    /// `require_alias`.
    pub require_alias: bool,
}

fn read_optional_index(input: &mut Input<'_>) -> Result<Option<IndexRequest>, Error> {
    if input.bool("an update's document")? {
        IndexRequest::read_thin(input).map(Some)
    } else {
        Ok(None)
    }
}

fn write_optional_index(out: &mut Output<'_>, request: Option<&IndexRequest>) -> Result<(), Error> {
    match request {
        None => out.bool(false)?,
        Some(request) => {
            out.bool(true)?;
            request.write(out)?;
        }
    }
    Ok(())
}

impl UpdateRequest {
    /// `UpdateRequest(shardId, in)`.
    ///
    /// # Errors
    ///
    /// As the stream reads and the parts it holds.
    pub fn read_thin(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "an update request";
        let parent = TaskId::read(input)?;
        let index = if input.bool(what)? {
            Some(input.string(what)?)
        } else {
            None
        };
        Ok(Self {
            parent,
            index,
            timeout: TimeValue::read(input)?,
            concrete_index: input.optional_string(what)?,
            wait_for_active_shards: input.int(what)?,
            id: input.string(what)?,
            routing: input.optional_string(what)?,
            script: if input.bool(what)? {
                Some(Script::read(input)?)
            } else {
                None
            },
            retry_on_conflict: input.vint(what)?,
            refresh: RefreshPolicy::read(input)?,
            doc: read_optional_index(input)?,
            fetch_source: FetchSource::read_optional(input)?,
            upsert: read_optional_index(input)?,
            doc_as_upsert: input.bool(what)?,
            if_seq_no: input.zlong(what)?,
            if_primary_term: input.vlong(what)?,
            detect_noop: input.bool(what)?,
            scripted_upsert: input.bool(what)?,
            require_alias: input.bool(what)?,
        })
    }

    /// `UpdateRequest.writeThin`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.parent.write(out)?;
        match &self.index {
            None => out.bool(false)?,
            Some(index) => {
                out.bool(true)?;
                out.string(index)?;
            }
        }
        self.timeout.write(out)?;
        out.optional_string(self.concrete_index.as_deref())?;
        out.int(self.wait_for_active_shards)?;
        out.string(&self.id)?;
        out.optional_string(self.routing.as_deref())?;
        match &self.script {
            None => out.bool(false)?,
            Some(script) => {
                out.bool(true)?;
                script.write(out)?;
            }
        }
        out.vint(self.retry_on_conflict)?;
        self.refresh.write(out)?;
        write_optional_index(out, self.doc.as_ref())?;
        FetchSource::write_optional(self.fetch_source.as_ref(), out)?;
        write_optional_index(out, self.upsert.as_ref())?;
        out.bool(self.doc_as_upsert)?;
        out.zlong(self.if_seq_no)?;
        out.vlong(self.if_primary_term)?;
        out.bool(self.detect_noop)?;
        out.bool(self.scripted_upsert)?;
        out.bool(self.require_alias)?;
        Ok(())
    }
}
