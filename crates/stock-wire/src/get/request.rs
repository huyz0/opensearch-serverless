//! The shard get and multi-get requests and the multi-get answer.
//!
//! Ported from `server/src/main/java/org/opensearch/action/support/single/shard/SingleShardRequest.java`,
//! `action/get/GetRequest.java`, `MultiGetShardRequest.java`,
//! `MultiGetRequest.java` (`Item`), `MultiGetShardResponse.java` and
//! `MultiGetResponse.java` (`Failure`) at 3.10.0.

use oss_transport::stream::{Input, Output, TaskId};

use crate::Error;
use crate::bulk::item::VERSION_TYPES;
use crate::common::{FetchSource, read_enum_byte, read_optional_strings, write_optional_strings};
use crate::exception::WireException;
use crate::get::GetResult;
use crate::shard::ShardId;

/// `SingleShardRequest`'s fields, with the parent task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SingleShardHeader {
    /// The parent task.
    pub parent: TaskId,
    /// The shard the request was routed to.
    pub shard: Option<ShardId>,
    /// The index.
    pub index: Option<String>,
}

impl SingleShardHeader {
    /// `SingleShardRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        Ok(Self {
            parent: TaskId::read(input)?,
            shard: ShardId::read_optional(input)?,
            index: input.optional_string("a single shard request")?,
        })
    }

    /// `SingleShardRequest.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.parent.write(out)?;
        ShardId::write_optional(self.shard.as_ref(), out)?;
        out.optional_string(self.index.as_deref())?;
        Ok(())
    }
}

/// `GetRequest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetRequest {
    /// The shard request fields.
    pub header: SingleShardHeader,
    /// The document id.
    pub id: String,
    /// The routing.
    pub routing: Option<String>,
    /// The preference.
    pub preference: Option<String>,
    /// Whether to refresh first.
    pub refresh: bool,
    /// The stored fields asked for.
    pub stored_fields: Option<Vec<String>>,
    /// Whether the get is real time.
    pub realtime: bool,
    /// `VersionType` value.
    pub version_type: u8,
    /// The version to match.
    pub version: i64,
    /// What source to return.
    pub fetch_source: Option<FetchSource>,
}

impl GetRequest {
    /// `GetRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; an unknown version type is refused.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "a get request";
        Ok(Self {
            header: SingleShardHeader::read(input)?,
            id: input.string(what)?,
            routing: input.optional_string(what)?,
            preference: input.optional_string(what)?,
            refresh: input.bool(what)?,
            stored_fields: read_optional_strings(input, what)?,
            realtime: input.bool(what)?,
            version_type: read_enum_byte(input, "a version type", VERSION_TYPES)?,
            version: input.long(what)?,
            fetch_source: FetchSource::read_optional(input)?,
        })
    }

    /// `GetRequest.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.header.write(out)?;
        out.string(&self.id)?;
        out.optional_string(self.routing.as_deref())?;
        out.optional_string(self.preference.as_deref())?;
        out.bool(self.refresh)?;
        write_optional_strings(out, self.stored_fields.as_deref())?;
        out.bool(self.realtime)?;
        out.byte(self.version_type)?;
        out.long(self.version)?;
        FetchSource::write_optional(self.fetch_source.as_ref(), out)
    }
}

/// `MultiGetRequest.Item`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiGetItem {
    /// The index.
    pub index: String,
    /// The document id.
    pub id: String,
    /// The routing.
    pub routing: Option<String>,
    /// The stored fields asked for.
    pub stored_fields: Option<Vec<String>>,
    /// The version to match.
    pub version: i64,
    /// `VersionType` value.
    pub version_type: u8,
    /// What source to return.
    pub fetch_source: Option<FetchSource>,
}

/// `MultiGetShardRequest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiGetShardRequest {
    /// The shard request fields.
    pub header: SingleShardHeader,
    /// Each item with its position in the coordinator's request.
    pub items: Vec<(i32, MultiGetItem)>,
    /// The preference.
    pub preference: Option<String>,
    /// Whether to refresh first.
    pub refresh: bool,
    /// Whether the gets are real time.
    pub realtime: bool,
}

impl MultiGetShardRequest {
    /// `MultiGetShardRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; an unknown version type is refused.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "a multi-get shard request";
        let header = SingleShardHeader::read(input)?;
        // ALLOC: an item takes at least 14 bytes; the count is checked against the bytes left.
        let count = input.count(14, what)?;
        let mut items = Vec::with_capacity(count);
        for _ in 0..count {
            let location = input.vint(what)?;
            items.push((
                location,
                MultiGetItem {
                    index: input.string(what)?,
                    id: input.string(what)?,
                    routing: input.optional_string(what)?,
                    stored_fields: read_optional_strings(input, what)?,
                    version: input.long(what)?,
                    version_type: read_enum_byte(input, "a version type", VERSION_TYPES)?,
                    fetch_source: FetchSource::read_optional(input)?,
                },
            ));
        }
        Ok(Self {
            header,
            items,
            preference: input.optional_string(what)?,
            refresh: input.bool(what)?,
            realtime: input.bool(what)?,
        })
    }

    /// `MultiGetShardRequest.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.header.write(out)?;
        out.count(self.items.len())?;
        for (location, item) in &self.items {
            out.vint(*location)?;
            out.string(&item.index)?;
            out.string(&item.id)?;
            out.optional_string(item.routing.as_deref())?;
            write_optional_strings(out, item.stored_fields.as_deref())?;
            out.long(item.version)?;
            out.byte(item.version_type)?;
            FetchSource::write_optional(item.fetch_source.as_ref(), out)?;
        }
        out.optional_string(self.preference.as_deref())?;
        out.bool(self.refresh)?;
        out.bool(self.realtime)?;
        Ok(())
    }
}

/// `MultiGetResponse.Failure`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiGetFailure {
    /// The index.
    pub index: String,
    /// The document id.
    pub id: String,
    /// Why.
    pub cause: WireException,
}

/// One item of a `MultiGetShardResponse`: its position, and its document
/// or its failure (stock writes both slots, either may be empty).
#[derive(Debug, Clone, PartialEq)]
pub struct MultiGetShardItem {
    /// The position in the coordinator's request.
    pub location: i32,
    /// The document.
    pub response: Option<GetResult>,
    /// The failure.
    pub failure: Option<MultiGetFailure>,
}

/// `MultiGetShardResponse`.
#[derive(Debug, Clone, PartialEq)]
pub struct MultiGetShardResponse {
    /// The items.
    pub items: Vec<MultiGetShardItem>,
}

impl MultiGetShardResponse {
    /// `MultiGetShardResponse(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads, [`GetResult::read`] and [`WireException::read`].
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "a multi-get shard response";
        // ALLOC: an item takes at least 3 bytes; the count is checked against the bytes left.
        let count = input.count(3, what)?;
        let mut items = Vec::with_capacity(count);
        for _ in 0..count {
            let location = input.vint(what)?;
            let response = if input.bool(what)? {
                Some(GetResult::read(input)?)
            } else {
                None
            };
            let failure = if input.bool(what)? {
                Some(MultiGetFailure {
                    index: input.string(what)?,
                    id: input.string(what)?,
                    cause: WireException::read(input)?,
                })
            } else {
                None
            };
            items.push(MultiGetShardItem {
                location,
                response,
                failure,
            });
        }
        Ok(Self { items })
    }

    /// `MultiGetShardResponse.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.count(self.items.len())?;
        for item in &self.items {
            out.vint(item.location)?;
            match &item.response {
                None => out.bool(false)?,
                Some(response) => {
                    out.bool(true)?;
                    response.write(out)?;
                }
            }
            match &item.failure {
                None => out.bool(false)?,
                Some(failure) => {
                    out.bool(true)?;
                    out.string(&failure.index)?;
                    out.string(&failure.id)?;
                    failure.cause.write(out)?;
                }
            }
        }
        Ok(())
    }
}
