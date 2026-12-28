//! What a shard bulk's primary phase asks of the copies beyond the one
//! that applied it: a stock primary held on this member sends the bulk to
//! the shard's other copies, as Java's `ReplicationOperation` does; a
//! hybrid or ebs primary has none, its replicas reading the bucket.

use std::time::Instant;

use oss_stock_wire::bulk::{BulkShardRequest, BulkShardResponse};
use oss_stock_wire::shard::ShardId;
use oss_transport::exception::RemoteException;

use super::Shards;
use super::grow::Grow;
use super::write::apply;

/// Replicates a primary's bulk to the shard's other copies.
pub(crate) trait Replicate: Send + Sync {
    /// Sends `request`, as the primary answered it in `response`, to every
    /// other copy of `shard` held as the primary's replication group, and
    /// sets `response`'s shard info to the copies it reached. A primary
    /// held elsewhere than this implementation holds it leaves `response`
    /// as it is.
    ///
    /// # Errors
    ///
    /// The primary no longer able to answer: its copy gone, or the
    /// manager refusing to fail a replica because the primary was
    /// replaced.
    fn replicate(
        &self,
        shard: &ShardId,
        request: &BulkShardRequest,
        response: &mut BulkShardResponse,
    ) -> Result<(), RemoteException>;
}

/// Applies `request` on the primary of `shard` held in `shards`, then sends
/// it to the shard's other copies where the member replicates.
///
/// # Errors
///
/// As [`apply`] and [`Replicate::replicate`] refuse.
pub(super) fn applied(
    (shards, grow, replicate): (&dyn Shards, Option<&dyn Grow>, Option<&dyn Replicate>),
    shard: &ShardId,
    request: &BulkShardRequest,
    until: Instant,
) -> Result<BulkShardResponse, RemoteException> {
    let mut response = apply((shards, grow), shard, request, until)?;
    if let Some(replicate) = replicate {
        replicate.replicate(shard, request, &mut response)?;
    }
    Ok(response)
}
