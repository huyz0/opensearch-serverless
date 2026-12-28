//! `handoff_primary_context`: on a primary relocation, the old primary hands
//! the new one its replication tracking state.
//!
//! Ported from `RecoveryHandoffPrimaryContextRequest.java` and
//! `index/seqno/ReplicationTracker.java` (`PrimaryContext`, `CheckpointState`)
//! at 3.10.0.
//!
//! The context ends with the shard's `IndexShardRoutingTable`, whose copies
//! are `ShardRouting`s. That codec belongs to the cluster state crate, which
//! sits in this crate's own layer, so the context is generic over the
//! routing table: a caller above both reads it with that crate's reader.
//! [`RawRouting`] keeps the routing table as its bytes, which works because
//! it is the request's last field.

use oss_transport::stream::{Input, Output, TaskId};

use crate::Error;
use crate::common::preallocated;
use crate::shard::ShardId;

const WHAT: &str = "a primary context";

/// `ReplicationTracker.CheckpointState`: what the primary tracks of one
/// copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckpointState {
    /// The copy's local checkpoint.
    pub local_checkpoint: i64,
    /// The global checkpoint the copy knows.
    pub global_checkpoint: i64,
    /// Whether the copy is in the in-sync set.
    pub in_sync: bool,
    /// Whether the primary tracks the copy's checkpoints.
    pub tracked: bool,
    /// Whether writes are replicated to the copy (since 2.5).
    pub replicated: bool,
}

impl CheckpointState {
    /// `CheckpointState(StreamInput)` at 3.10.0.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        Ok(Self {
            local_checkpoint: input.zlong(WHAT)?,
            global_checkpoint: input.zlong(WHAT)?,
            in_sync: input.bool(WHAT)?,
            tracked: input.bool(WHAT)?,
            replicated: input.bool(WHAT)?,
        })
    }

    /// `writeTo` at 3.10.0.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.zlong(self.local_checkpoint)?;
        out.zlong(self.global_checkpoint)?;
        out.bool(self.in_sync)?;
        out.bool(self.tracked)?;
        out.bool(self.replicated)?;
        Ok(())
    }
}

/// `ReplicationTracker.PrimaryContext`, its routing table of type `R`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrimaryContext<R> {
    /// The cluster state version the tracker last applied.
    pub cluster_state_version: i64,
    /// Each tracked copy's state by allocation id, in the order the sender's
    /// map iterated them.
    pub checkpoints: Vec<(String, CheckpointState)>,
    /// The shard's routing table (`IndexShardRoutingTable`).
    pub routing: R,
}

impl<R> PrimaryContext<R> {
    /// `PrimaryContext(StreamInput)`, the routing table read by
    /// `read_routing`.
    ///
    /// # Errors
    ///
    /// As the stream reads and `read_routing`.
    pub fn read(
        input: &mut Input<'_>,
        read_routing: impl FnOnce(&mut Input<'_>) -> Result<R, Error>,
    ) -> Result<Self, Error> {
        let cluster_state_version = input.vlong(WHAT)?;
        // An entry is a string and five bytes of state at least.
        let count = input.count(6, WHAT)?;
        let mut checkpoints = preallocated(count);
        for _ in 0..count {
            let allocation_id = input.string(WHAT)?;
            // ALLOC: one entry per 6 bytes left at most, checked by `count`.
            checkpoints.push((allocation_id, CheckpointState::read(input)?));
        }
        Ok(Self {
            cluster_state_version,
            checkpoints,
            routing: read_routing(input)?,
        })
    }

    /// `PrimaryContext.writeTo`, the routing table written by
    /// `write_routing`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit; a negative version; as `write_routing`.
    pub fn write(
        &self,
        out: &mut Output<'_>,
        write_routing: impl FnOnce(&R, &mut Output<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        out.vlong(self.cluster_state_version)?;
        out.count(self.checkpoints.len())?;
        for (allocation_id, state) in &self.checkpoints {
            out.string(allocation_id)?;
            state.write(out)?;
        }
        write_routing(&self.routing, out)
    }
}

/// A routing table kept as the bytes it was read from: every byte left in
/// the message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawRouting(pub Vec<u8>);

impl RawRouting {
    /// Takes the rest of the message.
    ///
    /// # Errors
    ///
    /// None; the signature is a routing reader's.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let rest = input.remaining();
        // ALLOC: the rest of the message, already present in the input.
        Ok(Self(input.take(rest, WHAT)?.to_vec()))
    }

    /// Writes the bytes back.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.bytes(&self.0)?;
        Ok(())
    }
}

/// `RecoveryHandoffPrimaryContextRequest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffPrimaryContextRequest<R> {
    /// The parent task.
    pub parent: TaskId,
    /// The recovery's id on the target.
    pub recovery_id: i64,
    /// The shard.
    pub shard: ShardId,
    /// The old primary's tracking state.
    pub context: PrimaryContext<R>,
}

impl<R> HandoffPrimaryContextRequest<R> {
    /// `RecoveryHandoffPrimaryContextRequest(StreamInput)`, the routing
    /// table read by `read_routing`.
    ///
    /// # Errors
    ///
    /// As the stream reads and `read_routing`; bytes left over.
    pub fn read(
        input: &mut Input<'_>,
        read_routing: impl FnOnce(&mut Input<'_>) -> Result<R, Error>,
    ) -> Result<Self, Error> {
        let request = Self {
            parent: TaskId::read(input)?,
            recovery_id: input.long(WHAT)?,
            shard: ShardId::read(input)?,
            context: PrimaryContext::read(input, read_routing)?,
        };
        input.finish(WHAT)?;
        Ok(request)
    }

    /// `writeTo`, the routing table written by `write_routing`.
    ///
    /// # Errors
    ///
    /// As the parts' writes.
    pub fn write(
        &self,
        out: &mut Output<'_>,
        write_routing: impl FnOnce(&R, &mut Output<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.parent.write(out)?;
        out.long(self.recovery_id)?;
        self.shard.write(out)?;
        self.context.write(out, write_routing)
    }
}
