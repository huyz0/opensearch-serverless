//! `indices:monitor/stats[n]`: the node-level request of an index stats
//! broadcast (`TransportBroadcastByNodeAction`), which names the copies the
//! coordinator's routing table places on this node, answered with each
//! copy's `ShardStats`.
//!
//! The statistics are the engines' ([`Shards::stats`]); the rest of a
//! `ShardStats` is what this node can say honestly: the routing the
//! coordinator sent, no commit, sequence number, retention lease or polling
//! ingest statistics (each optional on the wire), and the data path: a
//! stock copy's is the stock copies' directory, the path the node's fs
//! statistics report, so Java's disk threshold decider counts the copy
//! against that disk; a copy kept in the bucket has none.
//!
//! A copy named that this node does not hold, under the allocation id
//! named, is left out of the results: a Java node answers it with a
//! shard-not-available failure, which the coordinator counts as neither a
//! success nor a failure, and a copy left out counts the same. Statistics
//! the engines refuse fail the whole node request, which the coordinator
//! reports as a failure of each copy it named here: Java reports each
//! failing copy apart, but this node does not write a shard failure's
//! exception list yet.

use std::sync::Arc;

use oss_stock_cluster_state::routing::shard::ShardRouting;
use oss_stock_wire::shard::ShardId;
use oss_stock_wire::stats::CommonStatsFlags;
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output, TaskId};

use super::broadcast::broadcast_request;
use super::{Shards, refuse};

/// `IndicesStatsAction.NAME` + `[n]`.
pub(super) const STATS_NODE: &str = "indices:monitor/stats[n]";

const WHAT: &str = "an index stats node request";

/// The node request's copies, with the sections asked, and the node named.
struct Asked {
    flags: CommonStatsFlags,
    copies: Vec<(ShardId, ShardRouting)>,
    node: String,
}

fn state_error(e: &oss_stock_cluster_state::StateError) -> RemoteException {
    // ALLOC: one message per refused request.
    refuse::unsupported(format!("{WHAT} is malformed: {e}"))
}

/// `NodeRequest(StreamInput)`: its parent task, the `IndicesStatsRequest`
/// (a broadcast request, then `CommonStatsFlags`), the copies as full
/// `ShardRouting`s, and the node id.
fn read(message: &[u8]) -> Result<Asked, RemoteException> {
    let malformed = |e| refuse::malformed(&oss_stock_wire::Error::from(e));
    let mut input = Input::new(message);
    TaskId::read(&mut input).map_err(malformed)?;
    broadcast_request(&mut input, WHAT)?;
    let flags = CommonStatsFlags::read(&mut input).map_err(|e| refuse::malformed(&e))?;
    let count = input.vint(WHAT).map_err(malformed)?;
    let count = usize::try_from(count).map_err(|_| {
        // ALLOC: one message per refused request.
        refuse::unsupported(format!("{WHAT} naming {count} copies"))
    })?;
    // ALLOC: one entry a copy named, each read from the frame's bytes.
    let mut copies = Vec::new();
    for _ in 0..count {
        let shard = ShardId::read(&mut input).map_err(|e| refuse::malformed(&e))?;
        let routing = ShardRouting::read(&mut input).map_err(|e| state_error(&e))?;
        copies.push((shard, routing));
    }
    let node = input.string(WHAT).map_err(malformed)?;
    input.finish(WHAT).map_err(malformed)?;
    Ok(Asked {
        flags,
        copies,
        node,
    })
}

/// The handler.
pub(super) struct Stats {
    shards: Arc<dyn Shards>,
    data_path: Option<super::DataPath>,
}

impl Stats {
    pub(super) fn new(shards: Arc<dyn Shards>, data_path: Option<super::DataPath>) -> Self {
        Self { shards, data_path }
    }
}

impl Stats {
    /// The statistics of each copy named that this node holds, in the
    /// order named; a copy not held here under the allocation id named, or
    /// whose engine answers it is not available, is left out.
    fn gathered(
        &self,
        asked: &Asked,
    ) -> Result<Vec<(usize, oss_stock_wire::stats::CommonStats)>, RemoteException> {
        // ALLOC: one result a copy named, bounded by the request.
        let mut found = Vec::new();
        for (at, (shard, routing)) in asked.copies.iter().enumerate() {
            let named = routing.allocation_id.as_ref().map(|a| a.id.as_str());
            let held = self
                .shards
                .copy(shard)
                .is_some_and(|copy| named == Some(copy.allocation_id.as_str()));
            if !held {
                continue;
            }
            match self.shards.stats(shard, &asked.flags) {
                Ok(stats) => found.push((at, stats)),
                // Gone between the two looks (a close in flight, another
                // incarnation): left out, as a copy not held is.
                Err(e) if refuse::shard_not_available(&e) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(found)
    }
}

impl Handler for Stats {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let asked = read(request.message)?;
        let found = self.gathered(&asked)?;
        let written = |e: oss_stock_wire::Error| refuse::malformed(&e);
        // `NodeResponse.writeTo`: the node, the copies asked, each result.
        out.string(&asked.node).map_err(|e| written(e.into()))?;
        let total = i32::try_from(asked.copies.len()).unwrap_or(i32::MAX);
        out.vint(total).map_err(|e| written(e.into()))?;
        let results = i32::try_from(found.len()).unwrap_or(i32::MAX);
        out.vint(results).map_err(|e| written(e.into()))?;
        for (at, stats) in &found {
            let (shard, routing) = &asked.copies[*at];
            // `writeOptionalWriteable(ShardStats)`.
            out.bool(true).map_err(|e| written(e.into()))?;
            shard.write(out).map_err(written)?;
            routing.write(out).map_err(|e| state_error(&e))?;
            stats.write(out).map_err(written)?;
            // No commit stats; state and data paths, not custom.
            let path = self.data_path.as_ref().and_then(|p| p(shard));
            let path = path.as_deref().unwrap_or("");
            out.bool(false).map_err(|e| written(e.into()))?;
            out.string(path).map_err(|e| written(e.into()))?;
            out.string(path).map_err(|e| written(e.into()))?;
            out.bool(false).map_err(|e| written(e.into()))?;
            // No sequence number, retention lease or polling ingest stats;
            // the last is on the wire from 3.0, and this member speaks
            // only 3.10.0.
            for _ in 0..3 {
                out.bool(false).map_err(|e| written(e.into()))?;
            }
        }
        // An exception list, empty.
        out.bool(true).map_err(|e| written(e.into()))?;
        out.vint(0).map_err(|e| written(e.into()))?;
        Ok(())
    }
}
