//! `indices:admin/close[s]`: the shard request a stock index close sends,
//! through the cluster manager's reroute phase, to the node holding each
//! primary, twice: a sync pass syncs the copy's translog, a verify pass checks
//! that nothing acknowledged is left out of its last commit and flushes.
//!
//! The engine answers both (see [`super::Shards::verify_close`]). A Java
//! primary goes on to send each phase to its replicas; a hybrid or ebs
//! replica reads the primary's commits from the bucket, so the answer
//! says one copy, one successful, as a bulk's does, on purpose.

use std::sync::Arc;

use oss_stock_cluster_state::blocks::ClusterBlock;
use oss_stock_wire::bulk::{ReplicationHeader, Target};
use oss_stock_wire::shard::ShardId;
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};

use super::write::{one_copy, primary};
use super::{Shards, refuse};

/// `CloseIndexAction.NAME` + `[s]`: `TransportVerifyShardBeforeCloseAction`.
pub(super) const CLOSE_SHARD: &str = "indices:admin/close[s]";

const WHAT: &str = "a shard close";

/// One phase of an index close, as a primary held here is asked it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CloseAsk {
    /// The shard.
    pub(crate) shard: ShardId,
    /// The id of the block the close put on the index.
    pub(crate) block_id: i32,
    /// That block's uuid: each close puts a block of its own.
    pub(crate) block_uuid: Option<String>,
    /// The sync pass (`phase1`) rather than the verify pass.
    pub(crate) phase1: bool,
    /// A close's verify, rather than an index block's
    /// (`indices:admin/block/add[s]`), which has only the verify pass.
    pub(crate) closing: bool,
    /// Whether the block refuses writes (`ClusterBlockLevel.WRITE` among
    /// its levels): only then must the verify publish every write.
    pub(crate) writes: bool,
}

/// `ShardRequest(StreamInput)`: the replication fields, the closing
/// `ClusterBlock`, then whether this is the sync pass.
pub(super) fn read(message: &[u8]) -> Result<CloseAsk, RemoteException> {
    let malformed = |e| refuse::malformed(&oss_stock_wire::Error::from(e));
    let mut input = Input::new(message);
    let header = ReplicationHeader::read(&mut input, false).map_err(|e| refuse::malformed(&e))?;
    let block = ClusterBlock::read(&mut input)
        // ALLOC: one message per refused request.
        .map_err(|e| refuse::unsupported(format!("{WHAT} is malformed: {e}")))?;
    let phase1 = input.bool(WHAT).map_err(malformed)?;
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
        block_uuid: block.uuid,
        phase1,
        closing: true,
        writes: true,
    })
}

/// The `close[s]` handler.
pub(super) struct Close {
    shards: Arc<dyn Shards>,
}

impl Close {
    pub(super) fn new(shards: Arc<dyn Shards>) -> Self {
        Self { shards }
    }
}

impl Handler for Close {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let ask = read(request.message)?;
        primary(self.shards.as_ref(), &ask.shard)?;
        self.shards.verify_close(&ask)?;
        one_copy().write(out).map_err(|e| refuse::malformed(&e))
    }
}
