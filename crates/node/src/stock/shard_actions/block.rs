//! `indices:admin/block/add[s]`: the shard request a stock index block
//! (`PUT /<index>/_block/write`, and the other API blocks) sends, through
//! the cluster manager's reroute phase, to the node holding each primary,
//! once the block is applied with a uuid of its own. A Java primary checks
//! it holds every operation permit and that the block is applied.
//!
//! Here the engine answers it as a close's verify pass
//! ([`super::Shards::verify_close`]): the block applied, no write in
//! flight, and every acknowledged write in the published commit, so a
//! verified write block leaves the bucket holding everything acknowledged.
//! As for a close, the answer says one copy, one successful.

use std::sync::Arc;

use oss_stock_cluster_state::blocks::ClusterBlock;
use oss_stock_wire::bulk::{ReplicationHeader, Target};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};

use super::close::CloseAsk;
use super::write::{one_copy, primary};
use super::{Shards, refuse};

/// `TransportVerifyShardIndexBlockAction.NAME` + `[s]`.
pub(super) const BLOCK_SHARD: &str = "indices:admin/block/add[s]";

const WHAT: &str = "a shard block";

/// `ClusterBlockLevel.WRITE`'s id.
const WRITE_LEVEL: i32 = 1;

/// `ShardRequest(StreamInput)`: the replication fields, then the block.
pub(super) fn read(message: &[u8]) -> Result<CloseAsk, RemoteException> {
    let malformed = |e| refuse::malformed(&oss_stock_wire::Error::from(e));
    let mut input = Input::new(message);
    let header = ReplicationHeader::read(&mut input, false).map_err(|e| refuse::malformed(&e))?;
    let block = ClusterBlock::read(&mut input)
        // ALLOC: one message per refused request.
        .map_err(|e| refuse::unsupported(format!("{WHAT} is malformed: {e}")))?;
    input.finish(WHAT).map_err(malformed)?;
    let Target::Full {
        shard: Some(shard), ..
    } = header.target
    else {
        // ALLOC: one message per refused request.
        return Err(refuse::unsupported(format!("{WHAT} that names no shard")));
    };
    Ok(CloseAsk {
        shard,
        block_id: block.id,
        writes: block.levels.contains(&WRITE_LEVEL),
        block_uuid: block.uuid,
        phase1: false,
        closing: false,
    })
}

/// The `block/add[s]` handler.
pub(super) struct Block {
    shards: Arc<dyn Shards>,
}

impl Block {
    pub(super) fn new(shards: Arc<dyn Shards>) -> Self {
        Self { shards }
    }
}

impl Handler for Block {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let ask = read(request.message)?;
        primary(self.shards.as_ref(), &ask.shard)?;
        self.shards.verify_close(&ask)?;
        one_copy().write(out).map_err(|e| refuse::malformed(&e))
    }
}

#[cfg(test)]
#[path = "block_tests.rs"]
mod tests;
