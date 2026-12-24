//! The shard bulk request: `BulkShardRequest` and its `BulkItemRequest`s,
//! as sent under `[s]`, and wrapped for the primary (`[s][p]`) and replica
//! (`[s][r]`) phases.
//!
//! Ported from `server/src/main/java/org/opensearch/action/bulk/BulkShardRequest.java`
//! and `BulkItemRequest.java` (`writeThin`) at 3.10.0.

use oss_transport::stream::{Input, Output};

use crate::Error;
use crate::bulk::item::DocWriteRequest;
use crate::bulk::replication::{Concrete, RefreshPolicy, ReplicationHeader, Target};
use crate::bulk::response::BulkItemResponse;

/// `BulkItemRequest`.
#[derive(Debug, Clone, PartialEq)]
pub struct BulkItemRequest {
    /// The item's position in the coordinator's bulk.
    pub id: i32,
    /// The write.
    pub request: DocWriteRequest,
    /// The primary's result, set on the replica phase.
    pub primary_response: Option<BulkItemResponse>,
}

/// `BulkShardRequest`.
#[derive(Debug, Clone, PartialEq)]
pub struct BulkShardRequest {
    /// The replication fields, in their full form; the shard id is always
    /// present.
    pub header: ReplicationHeader,
    /// The refresh policy.
    pub refresh: RefreshPolicy,
    /// The items; `None` where Java's array holds null.
    pub items: Vec<Option<BulkItemRequest>>,
}

impl BulkShardRequest {
    /// `BulkShardRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for a shard bulk with no shard id (its items
    /// would be in the full form, which no node sends), and as the items
    /// read.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "a bulk shard request";
        let header = ReplicationHeader::read(input, false)?;
        if !matches!(header.target, Target::Full { shard: Some(_), .. }) {
            return Err(Error::unsupported(what, "no shard id"));
        }
        let refresh = RefreshPolicy::read(input)?;
        // ALLOC: an item takes at least 1 byte; the count is checked against the bytes left.
        let count = input.count(1, what)?;
        let mut items = Vec::with_capacity(count);
        for _ in 0..count {
            items.push(if input.bool(what)? {
                Some(BulkItemRequest {
                    id: input.vint(what)?,
                    request: DocWriteRequest::read_thin(input)?,
                    primary_response: if input.bool(what)? {
                        Some(BulkItemResponse::read_thin(input)?)
                    } else {
                        None
                    },
                })
            } else {
                None
            });
        }
        Ok(Self {
            header,
            refresh,
            items,
        })
    }

    /// `BulkShardRequest.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.header.write(out)?;
        self.refresh.write(out)?;
        out.count(self.items.len())?;
        for item in &self.items {
            let Some(item) = item else {
                out.bool(false)?;
                continue;
            };
            out.bool(true)?;
            out.vint(item.id)?;
            item.request.write_thin(out)?;
            match &item.primary_response {
                None => out.bool(false)?,
                Some(response) => {
                    out.bool(true)?;
                    response.write_thin(out)?;
                }
            }
        }
        Ok(())
    }

    /// The primary phase's request (`[s][p]`).
    ///
    /// # Errors
    ///
    /// As [`BulkShardRequest::read`].
    pub fn read_primary(input: &mut Input<'_>) -> Result<Concrete<Self>, Error> {
        Concrete::read(input, false, Self::read)
    }

    /// The replica phase's request (`[s][r]`).
    ///
    /// # Errors
    ///
    /// As [`BulkShardRequest::read`].
    pub fn read_replica(input: &mut Input<'_>) -> Result<Concrete<Self>, Error> {
        Concrete::read(input, true, Self::read)
    }

    /// Writes a primary or replica phase request.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write_concrete(concrete: &Concrete<Self>, out: &mut Output<'_>) -> Result<(), Error> {
        concrete.write(out, Self::write)
    }
}
