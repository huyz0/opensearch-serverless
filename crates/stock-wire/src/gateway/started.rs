//! The answers to `started_shards[n]` and `started_shards_batch[n]`: which
//! copy of a shard this node holds, if any.
//!
//! Ported from `TransportNodesGatewayStartedShardHelper.GatewayStartedShard`,
//! `TransportNodesListGatewayStartedShards.NodeGatewayStartedShards` and
//! `TransportNodesListGatewayStartedShardsBatch.NodeGatewayStartedShardsBatch`
//! at 3.10.0. The one-shard response writes the same fields as
//! `GatewayStartedShard`, since every version it talks to is past 2.3.

use oss_transport::node::DiscoveryNode;
use oss_transport::stream::{Input, Output};

use crate::Error;
use crate::common::preallocated;
use crate::exception::WireException;
use crate::gateway::checkpoint::ReplicationCheckpoint;
use crate::gateway::{read_flagged, write_flagged};
use crate::shard::ShardId;

/// What a node says of one shard. All empty (no allocation id, not
/// primary, no exception) means it holds no copy.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GatewayStartedShard {
    /// The allocation id of the copy on disk, when there is one.
    pub allocation_id: Option<String>,
    /// Whether that copy was a primary.
    pub primary: bool,
    /// Why the copy could not be read, when it could not.
    pub store_exception: Option<WireException>,
    /// The copy's replication checkpoint, when it has one.
    pub checkpoint: Option<ReplicationCheckpoint>,
}

impl GatewayStartedShard {
    const WHAT: &'static str = "a gateway started shard";

    /// `GatewayStartedShard(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; an exception whose fields are not ported.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let allocation_id = input.optional_string(Self::WHAT)?;
        let primary = input.bool(Self::WHAT)?;
        let store_exception = read_flagged(input, Self::WHAT, WireException::read)?;
        let checkpoint = read_flagged(input, Self::WHAT, ReplicationCheckpoint::read)?;
        Ok(Self {
            allocation_id,
            primary,
            store_exception,
            checkpoint,
        })
    }

    /// `GatewayStartedShard.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit; an exception built in Rust of a kind that
    /// is not written.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.optional_string(self.allocation_id.as_deref())?;
        out.bool(self.primary)?;
        write_flagged(self.store_exception.as_ref(), out, WireException::write)?;
        write_flagged(self.checkpoint.as_ref(), out, ReplicationCheckpoint::write)
    }
}

/// `started_shards[n]`'s response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeGatewayStartedShards {
    /// The answering node.
    pub node: DiscoveryNode,
    /// Its answer.
    pub shard: GatewayStartedShard,
}

impl NodeGatewayStartedShards {
    const WHAT: &'static str = "a node's started shard";

    /// `NodeGatewayStartedShards(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let node = DiscoveryNode::read(input)?;
        let shard = GatewayStartedShard::read(input)?;
        input.finish(Self::WHAT)?;
        Ok(Self { node, shard })
    }

    /// `NodeGatewayStartedShards.writeTo`.
    ///
    /// # Errors
    ///
    /// As [`GatewayStartedShard::write`].
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.node.write(out, true)?;
        self.shard.write(out)
    }
}

/// `started_shards_batch[n]`'s response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeGatewayStartedShardsBatch {
    /// The answering node.
    pub node: DiscoveryNode,
    /// Each shard asked about and the answer, `None` for a null one, in the
    /// order the sender's map iterated them.
    pub shards: Vec<(ShardId, Option<GatewayStartedShard>)>,
}

impl NodeGatewayStartedShardsBatch {
    const WHAT: &'static str = "a node's started shards batch";

    /// `NodeGatewayStartedShardsBatch(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let node = DiscoveryNode::read(input)?;
        // A shard id and a flag: 4 bytes at least.
        let count = input.count(4, Self::WHAT)?;
        let mut shards = preallocated(count);
        for _ in 0..count {
            let shard = ShardId::read(input)?;
            let answer = read_flagged(input, Self::WHAT, GatewayStartedShard::read)?;
            // ALLOC: one entry per 4 bytes left at most, checked by `count`.
            shards.push((shard, answer));
        }
        input.finish(Self::WHAT)?;
        Ok(Self { node, shards })
    }

    /// `NodeGatewayStartedShardsBatch.writeTo`.
    ///
    /// # Errors
    ///
    /// As [`GatewayStartedShard::write`].
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.node.write(out, true)?;
        out.count(self.shards.len())?;
        for (shard, answer) in &self.shards {
            shard.write(out)?;
            write_flagged(answer.as_ref(), out, GatewayStartedShard::write)?;
        }
        Ok(())
    }
}
