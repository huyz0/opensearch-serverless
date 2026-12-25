//! The shard-level actions a Java coordinator sends the node holding a
//! copy of a `hybrid` or `ebs` shard: the primary's bulk, a document get
//! and a shard's multi-get (spec `docs/specs/stock-shard-actions`).
//!
//! Each handler decodes the stock request with `oss-stock-wire`, checks it
//! is for the copy this node holds as Java's replication action checks it
//! (allocation id, primary term, primary or not), turns it into the request
//! the serverless writer or reader serves, and writes that engine's answer
//! back as the stock response. What the engines cannot answer is refused by
//! name, an item at a time where stock fails an item, never answered wrong.
//!
//! The engines are reached through [`Shards`], so the handlers neither open
//! nor find a shard themselves: the node's shard lifecycle implements it.
//! Until that lands a member holds no copy, and [`NoShards`] answers every
//! request as Java does for a shard a node does not have.

mod read;
mod refuse;
mod write;

use std::sync::Arc;

use oss_stock_wire::bulk::actions::{BULK_SHARD_PRIMARY, BULK_SHARD_REPLICA};
use oss_stock_wire::get::actions::{GET_SHARD, MGET_SHARD};
use oss_stock_wire::shard::ShardId;
use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::write::{BulkRequest, BulkResponse};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Handlers};

/// The copy of a shard this node holds, as the applied routing table
/// assigns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Copy {
    /// The copy's allocation id.
    pub(crate) allocation_id: String,
    /// Whether it is the primary.
    pub(crate) primary: bool,
    /// The index's primary term for the shard, from the applied state.
    pub(crate) primary_term: i64,
}

/// The serverless engines behind the shards this node holds.
///
/// Each call gets a request already checked against [`Shards::copy`]; an
/// error is the exception the Java coordinator gets for the whole request,
/// so it must be the one a Java data node throws in that case: a copy no
/// longer held or no longer writable (a fenced or handed-off writer) is
/// `ShardNotFoundException` or another of the shard-not-available
/// exceptions, which the coordinator retries on another copy or after the
/// next state; anything else fails the request.
pub(crate) trait Shards: Send + Sync {
    /// The copy of `shard` held here, or `None`.
    fn copy(&self, shard: &ShardId) -> Option<Copy>;

    /// Applies `request` on the shard's writer.
    ///
    /// # Errors
    ///
    /// The shard's writer refusing the whole request.
    fn bulk(&self, request: BulkRequest<'_>) -> Result<BulkResponse, RemoteException>;

    /// Reads one document from the shard.
    ///
    /// # Errors
    ///
    /// The shard refusing the read.
    fn get(&self, request: &GetRequest) -> Result<GetResponse, RemoteException>;
}

/// A node holding no shard: every request is for a shard it does not have.
pub(crate) struct NoShards;

impl Shards for NoShards {
    fn copy(&self, _: &ShardId) -> Option<Copy> {
        None
    }

    fn bulk(&self, request: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        Err(refuse::not_held_named(&request.index, request.shard))
    }

    fn get(&self, request: &GetRequest) -> Result<GetResponse, RemoteException> {
        Err(refuse::not_held_named(&request.index, request.shard))
    }
}

/// The actions [`add`] serves, by name.
#[cfg(test)]
pub(crate) const ACTIONS: [&str; 4] = [
    BULK_SHARD_PRIMARY,
    BULK_SHARD_REPLICA,
    GET_SHARD,
    MGET_SHARD,
];

/// Adds the shard-level actions' handlers, answering from `shards`.
pub(crate) fn add(handlers: &mut Handlers, shards: Arc<dyn Shards>) {
    let primary: Arc<dyn Handler> = Arc::new(write::Primary::new(Arc::clone(&shards)));
    handlers.insert(BULK_SHARD_PRIMARY.to_owned(), primary);
    handlers.insert(BULK_SHARD_REPLICA.to_owned(), Arc::new(write::Replica));
    handlers.insert(
        GET_SHARD.to_owned(),
        Arc::new(read::Get::new(Arc::clone(&shards))),
    );
    handlers.insert(MGET_SHARD.to_owned(), Arc::new(read::MultiGet::new(shards)));
}

#[cfg(test)]
#[path = "stub.rs"]
mod stub;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

#[cfg(test)]
#[path = "read_tests.rs"]
mod read_tests;

#[cfg(test)]
#[path = "write_tests.rs"]
mod write_tests;
