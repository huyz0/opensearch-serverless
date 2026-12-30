//! What a shard bulk's, refresh's or flush's primary phase asks of the
//! copies beyond the one that took it: a stock primary held on this member
//! sends it to the shard's other copies, as Java's `ReplicationOperation`
//! does; a hybrid or ebs primary has none, its replicas reading the bucket.

use std::time::Instant;

use oss_stock_wire::bulk::{BulkShardRequest, BulkShardResponse, ShardInfo};
use oss_stock_wire::shard::ShardId;
use oss_transport::exception::RemoteException;

use super::Shards;
use super::grow::Grow;
use super::write::apply;

/// Replicates a primary's bulk to the shard's other copies.
pub(crate) trait Replicate: Send + Sync {
    /// Sends `request`, as the primary answered it in `response`, to every
    /// other copy of `shard` held as the primary's replication group, and
    /// sets `response`'s shard info to the copies it reached. Called only
    /// for a primary whose [`Replicate::permit`] was taken.
    ///
    /// # Errors
    ///
    /// The primary no longer able to answer: its copy closed since the
    /// permit was taken, or the manager refusing to fail a replica
    /// because the primary was replaced.
    fn replicate(
        &self,
        shard: &ShardId,
        request: &BulkShardRequest,
        response: &mut BulkShardResponse,
    ) -> Result<(), RemoteException>;

    /// Takes a refresh or flush on a stock primary of `shard` held here: a
    /// flush commits the primary (a refresh was taken by the shard's
    /// engine already), then `request`, the shard request as the primary
    /// got it, goes to every other copy of the replication group. The
    /// copies it reached; `None` when the primary is not a stock one held
    /// here.
    ///
    /// # Errors
    ///
    /// The primary failing its flush.
    fn broadcast(
        &self,
        shard: &ShardId,
        asked: Broadcast,
        request: &[u8],
    ) -> Result<Option<ShardInfo>, RemoteException>;

    /// An operation permit of a primary of `shard` held here, taken before
    /// a write's or broadcast's primary phase and kept until its replica
    /// phases are answered; `None` for a primary
    /// this implementation does not hold.
    ///
    /// # Errors
    ///
    /// The primary relocated, or handing off to its relocation target: the
    /// request is to be routed again on a later state.
    fn permit(&self, _shard: &ShardId) -> Result<Option<Box<dyn Send>>, RemoteException> {
        Ok(None)
    }
}

/// A refresh or flush a broadcast asks of a shard's primary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Broadcast {
    /// `indices:admin/refresh[s]`.
    Refresh,
    /// `indices:admin/flush[s]`, with its `force`.
    Flush {
        /// Commit even when nothing changed since the last commit.
        force: bool,
    },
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
    let permit = replicate.map(|r| r.permit(shard)).transpose()?.flatten();
    let mut response = apply((shards, grow), shard, request, until)?;
    // Only a primary held here when the write began has copies to reach.
    if let (Some(replicate), Some(_)) = (replicate, &permit) {
        replicate.replicate(shard, request, &mut response)?;
    }
    drop(permit);
    Ok(response)
}
