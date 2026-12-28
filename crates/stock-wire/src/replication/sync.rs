//! The replicated requests a primary sends its copies besides the shard
//! bulk: the global checkpoint sync, the two retention lease syncs and the
//! primary-replica resync after a promotion, with `ReplicationResponse`,
//! their answer.
//!
//! Ported from `server/src/main/java/org/opensearch/index/seqno/GlobalCheckpointSyncAction.java`,
//! `RetentionLeaseSyncAction.java`, `RetentionLeaseBackgroundSyncAction.java`
//! (each `Request` and `Response`), `RetentionLeases.java`,
//! `action/resync/ResyncReplicationRequest.java`, `ResyncReplicationResponse.java`
//! and `action/support/replication/ReplicationResponse.java` at 3.10.0. The
//! primary (`[p]`) and replica (`[r]`) phases wrap each request in
//! [`Concrete`](crate::bulk::Concrete).

use oss_transport::stream::{Input, Output};

use crate::Error;
use crate::bulk::{Concrete, RefreshPolicy, ReplicationHeader, ShardInfo};
use crate::common::preallocated;
use crate::gateway::RetentionLease;
use crate::replication::operation::Operation;

const WHAT: &str = "a replication request";

/// `RetentionLeases`: a copy's retention leases with the term and version
/// they were set at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetentionLeases {
    /// The primary term the leases were set under.
    pub primary_term: i64,
    /// Their version, raised by every change.
    pub version: i64,
    /// The leases, in the order the sender's map iterated them.
    pub leases: Vec<RetentionLease>,
}

impl RetentionLeases {
    /// `RetentionLeases(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "retention leases";
        let primary_term = input.vlong(what)?;
        let version = input.vlong(what)?;
        // A lease is two strings and two varints: 4 bytes at least.
        let count = input.count(4, what)?;
        let mut leases = preallocated(count);
        for _ in 0..count {
            // ALLOC: one lease per 4 bytes left at most, checked by `count`.
            leases.push(RetentionLease::read(input)?);
        }
        Ok(Self {
            primary_term,
            version,
            leases,
        })
    }

    /// `RetentionLeases.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit; a negative term, version or timestamp.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.vlong(self.primary_term)?;
        out.vlong(self.version)?;
        out.count(self.leases.len())?;
        for lease in &self.leases {
            lease.write(out)?;
        }
        Ok(())
    }
}

/// `GlobalCheckpointSyncAction.Request`: the replication fields alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalCheckpointSyncRequest {
    /// The replication fields, in their full form.
    pub header: ReplicationHeader,
}

impl GlobalCheckpointSyncRequest {
    /// `Request(StreamInput)`; bytes may follow (see [`read_bare`]).
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        Ok(Self {
            header: ReplicationHeader::read(input, false)?,
        })
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.header.write(out)
    }
}

/// `RetentionLeaseSyncAction.Request`: a replicated write carrying the
/// primary's leases, sent when a lease is added or removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetentionLeaseSyncRequest {
    /// The replication fields, in their full form.
    pub header: ReplicationHeader,
    /// The refresh policy (`ReplicatedWriteRequest`'s).
    pub refresh: RefreshPolicy,
    /// The leases.
    pub leases: RetentionLeases,
}

impl RetentionLeaseSyncRequest {
    /// `Request(StreamInput)`; bytes may follow (see [`read_bare`]).
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        Ok(Self {
            header: ReplicationHeader::read(input, false)?,
            refresh: RefreshPolicy::read(input)?,
            leases: RetentionLeases::read(input)?,
        })
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// As the parts' writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.header.write(out)?;
        self.refresh.write(out)?;
        self.leases.write(out)
    }
}

/// `RetentionLeaseBackgroundSyncAction.Request`: the primary's leases, sent
/// on a timer to renew them on the copies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetentionLeaseBackgroundSyncRequest {
    /// The replication fields, in their full form.
    pub header: ReplicationHeader,
    /// The leases.
    pub leases: RetentionLeases,
}

impl RetentionLeaseBackgroundSyncRequest {
    /// `Request(StreamInput)`; bytes may follow (see [`read_bare`]).
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        Ok(Self {
            header: ReplicationHeader::read(input, false)?,
            leases: RetentionLeases::read(input)?,
        })
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// As the parts' writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.header.write(out)?;
        self.leases.write(out)
    }
}

/// `ResyncReplicationRequest`: a batch of operations a newly promoted
/// primary sends its replicas, and the seq no above which they trim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResyncReplicationRequest {
    /// The replication fields, in their full form.
    pub header: ReplicationHeader,
    /// The refresh policy (`ReplicatedWriteRequest`'s).
    pub refresh: RefreshPolicy,
    /// Operations above this seq no are trimmed from the replica's
    /// translog; `-2` (unassigned) for none.
    pub trim_above_seq_no: i64,
    /// The primary's max seen auto-generated id timestamp.
    pub max_seen_auto_id_timestamp: i64,
    /// The operations.
    pub operations: Vec<Operation>,
}

impl ResyncReplicationRequest {
    /// `ResyncReplicationRequest(StreamInput)`; bytes may follow (see
    /// [`read_bare`]).
    ///
    /// # Errors
    ///
    /// As the stream reads and [`Operation::read`].
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        Ok(Self {
            header: ReplicationHeader::read(input, false)?,
            refresh: RefreshPolicy::read(input)?,
            trim_above_seq_no: input.zlong(WHAT)?,
            max_seen_auto_id_timestamp: input.zlong(WHAT)?,
            operations: Operation::read_array(input)?,
        })
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// As the parts' writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.header.write(out)?;
        self.refresh.write(out)?;
        out.zlong(self.trim_above_seq_no)?;
        out.zlong(self.max_seen_auto_id_timestamp)?;
        Operation::write_array(&self.operations, out)
    }
}

/// `ReplicationResponse` (and `RetentionLeaseSyncAction.Response`,
/// `ResyncReplicationResponse`, which add no fields): the answer to a
/// replicated request and to its primary phase.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReplicationResponse {
    /// How many copies applied it.
    pub shard_info: ShardInfo,
}

impl ReplicationResponse {
    /// `ReplicationResponse(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As [`ShardInfo::read`]; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let shard_info = ShardInfo::read(input)?;
        input.finish("a replication response")?;
        Ok(Self { shard_info })
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// As [`ShardInfo::write`].
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.shard_info.write(out)
    }
}

/// A request sent on its own (the reroute action, without `[p]` or `[r]`),
/// read whole. The requests' own `read`s leave the end to the caller,
/// since the replica phase puts checkpoints after them.
///
/// # Errors
///
/// As `read_request`; bytes left over.
pub fn read_bare<R>(
    input: &mut Input<'_>,
    read_request: impl FnOnce(&mut Input<'_>) -> Result<R, Error>,
) -> Result<R, Error> {
    let request = read_request(input)?;
    input.finish(WHAT)?;
    Ok(request)
}

/// A request wrapped for its primary (`replica` false) or replica phase,
/// read whole: nothing may be left after it.
///
/// # Errors
///
/// As [`Concrete::read`] and `read_request`; bytes left over.
pub fn read_concrete<R>(
    input: &mut Input<'_>,
    replica: bool,
    read_request: impl FnOnce(&mut Input<'_>) -> Result<R, Error>,
) -> Result<Concrete<R>, Error> {
    let concrete = Concrete::read(input, replica, read_request)?;
    input.finish(WHAT)?;
    Ok(concrete)
}
