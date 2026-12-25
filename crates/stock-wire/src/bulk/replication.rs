//! The fields every replicated write request and response carries.
//!
//! Ported from `server/src/main/java/org/opensearch/action/support/replication/ReplicationRequest.java`
//! (the full form and `writeThin`), `ReplicatedWriteRequest.java`,
//! `ReplicationResponse.java` (`ShardInfo` and its `Failure`) and
//! `TransportReplicationAction.java` (`ConcreteShardRequest` and
//! `ConcreteReplicaRequest`) at 3.10.0.

use oss_transport::stream::{Input, Output, TaskId};

use crate::Error;
use crate::common::{TimeValue, read_enum_byte};
use crate::exception::WireException;
use crate::shard::ShardId;

/// `WriteRequest.RefreshPolicy`, by ordinal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshPolicy {
    /// 0: `false`.
    None,
    /// 1: `true`.
    Immediate,
    /// 2: `wait_for`.
    WaitUntil,
}

impl RefreshPolicy {
    /// `RefreshPolicy.readFrom`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for an ordinal past `WAIT_UNTIL`.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        Ok(match read_enum_byte(input, "a refresh policy", 3)? {
            0 => Self::None,
            1 => Self::Immediate,
            _ => Self::WaitUntil,
        })
    }

    /// `RefreshPolicy.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(self, out: &mut Output<'_>) -> Result<(), Error> {
        out.byte(self as u8)?;
        Ok(())
    }
}

/// Where a request says its shard and index are: the full form a request
/// sent on its own carries, or the thin form of an item inside a shard
/// bulk, which leaves the shard to the bulk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// `writeTo`: the shard id when resolved, and the index.
    Full {
        /// The shard, once resolved.
        shard: Option<ShardId>,
        /// The index or alias named.
        index: String,
    },
    /// `writeThin`: the index only when it differs from the bulk shard's.
    Thin {
        /// The index, or `None` for the bulk shard's own.
        index: Option<String>,
    },
}

/// `ReplicationRequest`'s fields, with `TransportRequest`'s parent task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplicationHeader {
    /// The parent task.
    pub parent: TaskId,
    /// The shard and index.
    pub target: Target,
    /// `ActiveShardCount`: -2 default, -1 all, else the count.
    pub wait_for_active_shards: i32,
    /// How long to wait for the shard.
    pub timeout: TimeValue,
    /// The cluster state version the request was routed with.
    pub routed_version: i64,
}

impl ReplicationHeader {
    /// `ReplicationRequest(StreamInput)` for the full form, or
    /// `ReplicationRequest(ShardId, StreamInput)` for the thin form when
    /// `thin` is true.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>, thin: bool) -> Result<Self, Error> {
        let what = "a replication request";
        let parent = TaskId::read(input)?;
        let shard = if thin {
            None
        } else {
            ShardId::read_optional(input)?
        };
        let wait_for_active_shards = input.int(what)?;
        let timeout = TimeValue::read(input)?;
        let target = if thin {
            Target::Thin {
                index: if input.bool(what)? {
                    Some(input.string(what)?)
                } else {
                    None
                },
            }
        } else {
            Target::Full {
                shard,
                index: input.string(what)?,
            }
        };
        let routed_version = input.vlong(what)?;
        Ok(Self {
            parent,
            target,
            wait_for_active_shards,
            timeout,
            routed_version,
        })
    }

    /// `ReplicationRequest.writeTo` or `writeThin`, as the target says.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.parent.write(out)?;
        if let Target::Full { shard, .. } = &self.target {
            ShardId::write_optional(shard.as_ref(), out)?;
        }
        out.int(self.wait_for_active_shards)?;
        self.timeout.write(out)?;
        match &self.target {
            Target::Full { index, .. } => out.string(index)?,
            Target::Thin { index: None } => out.bool(false)?,
            Target::Thin { index: Some(index) } => {
                out.bool(true)?;
                out.string(index)?;
            }
        }
        out.vlong(self.routed_version)?;
        Ok(())
    }
}

/// A replication response's `ShardInfo`: how many copies the write
/// reached, and the copies that failed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShardInfo {
    /// Copies the write was sent to.
    pub total: i32,
    /// Copies that applied it.
    pub successful: i32,
    /// The copies that failed.
    pub failures: Vec<ShardFailure>,
}

/// `ShardInfo.Failure`: a copy that failed a write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardFailure {
    /// The shard.
    pub shard: ShardId,
    /// The node holding the copy.
    pub node: Option<String>,
    /// Why.
    pub cause: WireException,
    /// The `RestStatus` name, such as `INTERNAL_SERVER_ERROR`.
    pub status: String,
    /// Whether the copy was the primary.
    pub primary: bool,
}

impl ShardInfo {
    /// `ShardInfo(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "a shard info";
        let total = input.vint(what)?;
        let successful = input.vint(what)?;
        // ALLOC: a failure takes at least 8 bytes; the count is checked against the bytes left.
        let count = input.count(8, what)?;
        let mut failures = Vec::with_capacity(count);
        for _ in 0..count {
            failures.push(ShardFailure {
                shard: ShardId::read(input)?,
                node: input.optional_string(what)?,
                cause: WireException::read(input)?,
                status: input.string(what)?,
                primary: input.bool(what)?,
            });
        }
        Ok(Self {
            total,
            successful,
            failures,
        })
    }

    /// `ShardInfo.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.vint(self.total)?;
        out.vint(self.successful)?;
        out.count(self.failures.len())?;
        for failure in &self.failures {
            failure.shard.write(out)?;
            out.optional_string(failure.node.as_deref())?;
            failure.cause.write(out)?;
            out.string(&failure.status)?;
            out.bool(failure.primary)?;
        }
        Ok(())
    }
}

/// `ConcreteShardRequest` and `ConcreteReplicaRequest`: the allocation id
/// and primary term a primary or replica phase request is sent with, and
/// for a replica the checkpoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Concrete<R> {
    /// The allocation id of the copy it is for.
    pub target_allocation_id: String,
    /// The primary term it was sent under.
    pub primary_term: i64,
    /// For the replica phase: the global checkpoint and the max seq no of
    /// updates or deletes. `None` for the primary phase.
    pub replica: Option<ReplicaCheckpoints>,
    /// The request.
    pub request: R,
}

/// What `ConcreteReplicaRequest` adds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplicaCheckpoints {
    /// The primary's global checkpoint.
    pub global_checkpoint: i64,
    /// The max seq no of updates or deletes.
    pub max_seq_no_of_updates_or_deletes: i64,
}

impl<R> Concrete<R> {
    /// `ConcreteShardRequest(reader, StreamInput)`, then, for a replica,
    /// `ConcreteReplicaRequest`'s two zlongs.
    ///
    /// # Errors
    ///
    /// As the stream reads and `read_request`.
    pub fn read(
        input: &mut Input<'_>,
        replica: bool,
        read_request: impl FnOnce(&mut Input<'_>) -> Result<R, Error>,
    ) -> Result<Self, Error> {
        let what = "a concrete shard request";
        let target_allocation_id = input.string(what)?;
        let primary_term = input.vlong(what)?;
        let request = read_request(input)?;
        let replica = if replica {
            Some(ReplicaCheckpoints {
                global_checkpoint: input.zlong(what)?,
                max_seq_no_of_updates_or_deletes: input.zlong(what)?,
            })
        } else {
            None
        };
        Ok(Self {
            target_allocation_id,
            primary_term,
            replica,
            request,
        })
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit, and as `write_request`.
    pub fn write(
        &self,
        out: &mut Output<'_>,
        write_request: impl FnOnce(&R, &mut Output<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        out.string(&self.target_allocation_id)?;
        out.vlong(self.primary_term)?;
        write_request(&self.request, out)?;
        if let Some(replica) = self.replica {
            out.zlong(replica.global_checkpoint)?;
            out.zlong(replica.max_seq_no_of_updates_or_deletes)?;
        }
        Ok(())
    }
}

/// `TransportReplicationAction.ReplicaResponse`: a replica's answer to a
/// replica request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplicaResponse {
    /// The replica's local checkpoint.
    pub local_checkpoint: i64,
    /// The replica's global checkpoint.
    pub global_checkpoint: i64,
}

impl ReplicaResponse {
    /// `ReplicaResponse(StreamInput)`: two zlongs.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "a replica response";
        Ok(Self {
            local_checkpoint: input.zlong(what)?,
            global_checkpoint: input.zlong(what)?,
        })
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.zlong(self.local_checkpoint)?;
        out.zlong(self.global_checkpoint)?;
        Ok(())
    }
}
