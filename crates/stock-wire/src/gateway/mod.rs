//! The per-node fetches the cluster manager's gateway allocator sends
//! before it assigns an existing shard copy: which copies a node holds
//! (`started_shards`) and what files they hold (`shard/store`), each in its
//! one-shard form and its batch form.
//!
//! Stock 3.10.0 sends the batch forms by default
//! (`cluster.allocator.existing_shards_allocator.batch_enabled` is true and
//! every node is past 2.14), so a member must answer both. Ported from
//! `server/src/main/java/org/opensearch/gateway/TransportNodesListGatewayStartedShards.java`,
//! `TransportNodesListGatewayStartedShardsBatch.java`,
//! `TransportNodesGatewayStartedShardHelper.java`, and
//! `indices/store/TransportNodesListShardStoreMetadata.java`,
//! `TransportNodesListShardStoreMetadataBatch.java` and
//! `TransportNodesListShardStoreMetadataHelper.java`, at 3.10.0. A per-node
//! request is a `TransportRequest` (its parent task) and the shard or
//! shards; a per-node response is a `BaseNodeResponse` (the answering node,
//! with attributes) and the answer.

pub mod checkpoint;
pub mod started;
pub mod store;

pub use checkpoint::ReplicationCheckpoint;
pub use started::{GatewayStartedShard, NodeGatewayStartedShards, NodeGatewayStartedShardsBatch};
pub use store::{
    MetadataSnapshot, NodeStoreFilesMetadata, NodeStoreFilesMetadataBatch, RetentionLease,
    StoreFileMetadata, StoreFilesEntry, StoreFilesMetadata,
};

use oss_transport::stream::{Input, Output, TaskId};

use crate::Error;
use crate::common::preallocated;
use crate::shard::ShardId;

/// The per-node action names (`TransportNodesAction` adds `[n]`).
pub mod actions {
    /// `TransportNodesListGatewayStartedShards.ACTION_NAME` plus `[n]`.
    pub const STARTED_SHARDS: &str = "internal:gateway/local/started_shards[n]";
    /// `TransportNodesListGatewayStartedShardsBatch.ACTION_NAME` plus `[n]`.
    pub const STARTED_SHARDS_BATCH: &str = "internal:gateway/local/started_shards_batch[n]";
    /// `TransportNodesListShardStoreMetadata.ACTION_NAME` plus `[n]`.
    pub const SHARD_STORE: &str = "internal:cluster/nodes/indices/shard/store[n]";
    /// `TransportNodesListShardStoreMetadataBatch.ACTION_NAME` plus `[n]`.
    pub const SHARD_STORE_BATCH: &str = "internal:cluster/nodes/indices/shard/store/batch[n]";
}

/// The one-shard per-node request of both `started_shards[n]` and
/// `shard/store[n]`, which share their shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardRequest {
    /// The request's parent task.
    pub parent: TaskId,
    /// The shard asked about.
    pub shard: ShardId,
    /// The index's `index.data_path`, empty when it has none.
    pub custom_data_path: String,
}

impl ShardRequest {
    const WHAT: &'static str = "a gateway shard request";

    /// `NodeRequest(StreamInput)` of either action.
    ///
    /// # Errors
    ///
    /// As the stream reads; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let parent = TaskId::read(input)?;
        let shard = ShardId::read(input)?;
        let custom_data_path = input.string(Self::WHAT)?;
        input.finish(Self::WHAT)?;
        Ok(Self {
            parent,
            shard,
            custom_data_path,
        })
    }

    /// `NodeRequest.writeTo` of either action.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.parent.write(out)?;
        self.shard.write(out)?;
        out.string(&self.custom_data_path)?;
        Ok(())
    }
}

/// The batch per-node request of both `started_shards_batch[n]` and
/// `shard/store/batch[n]`: a map of shard to `ShardAttributes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchRequest {
    /// The request's parent task.
    pub parent: TaskId,
    /// Each shard asked about and its custom data path, in the order the
    /// sender's map iterated them.
    pub shards: Vec<(ShardId, String)>,
}

impl BatchRequest {
    const WHAT: &'static str = "a gateway batch request";

    /// `NodeRequest(StreamInput)` of either batch action.
    ///
    /// # Errors
    ///
    /// As the stream reads; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let parent = TaskId::read(input)?;
        // A shard id is two strings and a vint, then a string: 4 bytes.
        let count = input.count(4, Self::WHAT)?;
        let mut shards = preallocated(count);
        for _ in 0..count {
            let shard = ShardId::read(input)?;
            let path = input.string(Self::WHAT)?;
            // ALLOC: one entry per 4 bytes left at most, checked by `count`.
            shards.push((shard, path));
        }
        input.finish(Self::WHAT)?;
        Ok(Self { parent, shards })
    }

    /// `NodeRequest.writeTo` of either batch action.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.parent.write(out)?;
        out.count(self.shards.len())?;
        for (shard, path) in &self.shards {
            shard.write(out)?;
            out.string(path)?;
        }
        Ok(())
    }
}

/// `readBoolean` then the value when it is true: how the batch responses
/// write a shard's answer, which may be null.
fn read_flagged<T>(
    input: &mut Input<'_>,
    what: &'static str,
    read: impl FnOnce(&mut Input<'_>) -> Result<T, Error>,
) -> Result<Option<T>, Error> {
    if input.bool(what)? {
        read(input).map(Some)
    } else {
        Ok(None)
    }
}

/// The writing side of [`read_flagged`].
fn write_flagged<T>(
    value: Option<&T>,
    out: &mut Output<'_>,
    write: impl FnOnce(&T, &mut Output<'_>) -> Result<(), Error>,
) -> Result<(), Error> {
    match value {
        None => Ok(out.bool(false)?),
        Some(value) => {
            out.bool(true)?;
            write(value, out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shard::Index;

    fn shard(id: i32) -> ShardId {
        ShardId {
            index: Index {
                name: "logs".to_owned(),
                uuid: "u1".to_owned(),
            },
            id,
        }
    }

    #[test]
    fn a_batch_request_round_trips_and_bounds_its_count() {
        let request = BatchRequest {
            parent: TaskId::EMPTY,
            shards: vec![(shard(0), String::new()), (shard(1), "/data".to_owned())],
        };
        let mut buf = Vec::new();
        request.write(&mut Output::new(&mut buf, 1 << 12)).unwrap();
        assert_eq!(BatchRequest::read(&mut Input::new(&buf)).unwrap(), request);
        // An empty parent task (one byte), then a count of a million.
        let huge = [0u8, 0xc0, 0x84, 0x3d];
        assert!(BatchRequest::read(&mut Input::new(&huge)).is_err());
    }

    #[test]
    fn a_shard_request_refuses_trailing_bytes() {
        let request = ShardRequest {
            parent: TaskId::EMPTY,
            shard: shard(3),
            custom_data_path: String::new(),
        };
        let mut buf = Vec::new();
        request.write(&mut Output::new(&mut buf, 1 << 12)).unwrap();
        assert_eq!(ShardRequest::read(&mut Input::new(&buf)).unwrap(), request);
        buf.push(1);
        assert!(ShardRequest::read(&mut Input::new(&buf)).is_err());
    }
}
