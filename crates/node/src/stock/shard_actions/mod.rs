//! The shard-level actions a Java coordinator sends the node holding a
//! copy of a `hybrid` or `ebs` shard: the primary's bulk, a document get,
//! a shard's multi-get, the search phases, a broadcast's shard refresh
//! and flush, and a node's index stats (spec
//! `docs/specs/stock-shard-actions`).
//!
//! Each handler decodes the stock request with `oss-stock-wire`, checks it
//! is for the copy this node holds as Java's replication action checks it
//! (allocation id, primary term, primary or not), turns it into the request
//! the serverless writer or reader serves, and writes that engine's answer
//! back as the stock response. What the engines cannot answer is refused by
//! name, an item at a time where stock fails an item, never answered wrong.
//! The shard bulks run on a transport lane of their own ([`lanes`]), off
//! the shared workers, as a Java node runs them on its `write` pool.
//!
//! The engines are reached through [`Shards`], so the handlers neither open
//! nor find a shard themselves: the node's data plane implements it.
//! `NoShards`, in tests, answers every request as Java does for a shard a
//! node does not have.

mod aggs;
mod aggs_tree;
mod broadcast;
mod close;
pub(crate) mod cluster_growth;
mod contexts;
mod grow;
mod hop;
mod mapping_put;
mod read;
pub(crate) mod refuse;
mod search;
mod settled_wait;
mod stats;
mod write;

use std::sync::Arc;

pub(crate) use close::CloseAsk;
use cluster_growth::grower;
pub(crate) use grow::Grow;

use oss_stock_wire::bulk::actions::{BULK_SHARD, BULK_SHARD_PRIMARY, BULK_SHARD_REPLICA};
use oss_stock_wire::get::actions::{GET_SHARD, MGET_SHARD};
#[cfg(test)]
use oss_stock_wire::search::actions::{CAN_MATCH, FETCH_ID, FREE_CONTEXT, QUERY};
use oss_stock_wire::shard::ShardId;
use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::search_shard::Source;
use oss_transport::actions::write::{BulkRequest, BulkResponse};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Handlers, Lane};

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

    /// Runs a search's query phase on the shard, keeping what its fetch
    /// phase reads.
    ///
    /// The engine applies every field of [`SearchAsk::source`]: the query,
    /// `min_score`, `terminate_after`, `timeout_millis`, `fetch_source`
    /// (to each [`Row`]'s source) and `track_total_hits_up_to` (`None` is
    /// stock's 10,000, -1 none counted, `i32::MAX` an exact total), and
    /// answers its hits best first. It answers every aggregation of the
    /// source, in request order, an empty shard included (a `min` of
    /// positive infinity, a `stats` of count 0), and refuses an aggregation
    /// over a date field whose mapping names a format pattern, as the REST
    /// path's `resolve_source` does: a result carries only "a date", which
    /// is written in the default date format. It runs on the transport
    /// worker, as the serverless node's own shard handlers do.
    ///
    /// # Errors
    ///
    /// The shard refusing the search: a query it cannot run is an
    /// `IllegalArgumentException` or `QueryShardException` naming it.
    fn search(&self, ask: &SearchAsk<'_>) -> Result<Arc<dyn Searched>, RemoteException>;

    /// Makes every write the shard acknowledged before the call searchable
    /// on every copy, as a stock refresh of the primary and its replicas
    /// does, before it returns.
    ///
    /// Until the engines implement it, a refresh is refused by name, which
    /// fails that shard in the broadcast's answer.
    ///
    /// # Errors
    ///
    /// The shard refusing the refresh.
    fn refresh(&self, shard: &ShardId) -> Result<(), RemoteException> {
        // ALLOC: one message per refused request.
        Err(refuse::unsupported(format!(
            "a refresh of [{}][{}] is not served on this node yet",
            shard.index.name, shard.id
        )))
    }

    /// One phase of an index close on the shard's primary held here, as
    /// `TransportVerifyShardBeforeCloseAction` runs it on a Java primary:
    /// the sync pass makes what the copy acknowledged durable, the verify pass checks the
    /// close's block is applied here and that every acknowledged write is
    /// in the copy's published commit, writes held back while it looks.
    /// An engine with no bucket refuses it by name, which fails the close
    /// of that index.
    ///
    /// # Errors
    ///
    /// The shard refusing the close: the index is then not closed.
    fn verify_close(&self, ask: &CloseAsk) -> Result<(), RemoteException> {
        // ALLOC: one message per refused request.
        Err(refuse::unsupported(format!(
            "a close of [{}][{}] is not served on this node yet",
            ask.shard.index.name, ask.shard.id
        )))
    }

    /// The copy's statistics: the sections `flags` asks for, and no other,
    /// as a Java shard's `CommonStats` for the same flags carries them. A
    /// section the engine cannot count honestly is left absent (`None`),
    /// which Java's reduce and rendering accept, never answered at zero.
    /// The store section counts the bytes this node keeps for the copy (the
    /// disk decider reads it), with `reserved_size` at -1, unknown. Until the
    /// engines implement it, every call is refused by name, which fails the
    /// node's index stats request.
    ///
    /// # Errors
    ///
    /// The shard refusing the statistics.
    fn stats(
        &self,
        shard: &ShardId,
        flags: &oss_stock_wire::stats::CommonStatsFlags,
    ) -> Result<oss_stock_wire::stats::CommonStats, RemoteException> {
        let _ = flags;
        // ALLOC: one message per refused request.
        Err(refuse::unsupported(format!(
            "the statistics of [{}][{}] are not served on this node yet",
            shard.index.name, shard.id
        )))
    }
}

/// One shard's query phase, as the engines run it.
#[derive(Debug)]
#[allow(
    dead_code,
    reason = "read by the engines behind `Shards`, which the shard lifecycle implements"
)]
pub(crate) struct SearchAsk<'a> {
    /// The shard.
    pub(crate) shard: &'a ShardId,
    /// The source, its query already joined with the aliases' filter, from
    /// 0 and of the size the request's window spans (`from + size`): the
    /// coordinator picks the hits after `from` from every shard's top.
    pub(crate) source: &'a Source,
    /// What `now` means for the whole search, in epoch milliseconds.
    pub(crate) now_millis: i64,
}

/// A shard's best hits, by score, and its aggregations' results.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Top {
    /// How many documents matched.
    pub(crate) total: u64,
    /// Whether `total` is exact rather than a lower bound.
    pub(crate) exact: bool,
    /// The best score, `None` when none was computed.
    pub(crate) max_score: Option<f32>,
    /// The hits' scores, best first; a hit is named by its position here.
    pub(crate) scores: Vec<f32>,
    /// Whether the search timed out.
    pub(crate) timed_out: bool,
    /// Whether `terminate_after` ended it, when that was asked.
    pub(crate) terminated_early: Option<bool>,
    /// The aggregations' shard-level results, one for each asked, in
    /// request order, an empty shard's included.
    pub(crate) aggregations: Vec<oss_reader::aggs::partial::Partial>,
}

/// One hit as its fetch phase returns it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Row {
    /// The document id.
    pub(crate) id: String,
    /// The `_source` as the request's source filter leaves it; empty for
    /// none.
    pub(crate) source: Vec<u8>,
    /// The named queries the hit matches, in order, with their scores.
    pub(crate) matched: Vec<(String, f32)>,
    /// The `_routing` the document was written with.
    pub(crate) routing: Option<String>,
}

/// What a shard's query phase found, kept until its fetch phase.
pub(crate) trait Searched: Send + Sync {
    /// The hits, best first.
    fn top(&self) -> &Top;

    /// The hits at `positions` of [`Searched::top`], in that order.
    ///
    /// # Errors
    ///
    /// The shard failing to read them.
    fn rows(&self, positions: &[usize]) -> Result<Vec<Row>, RemoteException>;

    /// The bytes this result holds or keeps from being dropped (a reader
    /// snapshot it pins included), which bound how many are kept.
    fn bytes(&self) -> usize;
}

/// A node holding no shard: every request is for a shard it does not have.
#[cfg(test)]
pub(crate) struct NoShards;

#[cfg(test)]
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

    fn search(&self, ask: &SearchAsk<'_>) -> Result<Arc<dyn Searched>, RemoteException> {
        Err(refuse::not_held(ask.shard))
    }

    fn refresh(&self, shard: &ShardId) -> Result<(), RemoteException> {
        Err(refuse::not_held(shard))
    }
}

/// The actions [`add`] serves, by name.
#[cfg(test)]
pub(crate) const ACTIONS: [&str; 13] = [
    BULK_SHARD,
    BULK_SHARD_PRIMARY,
    BULK_SHARD_REPLICA,
    GET_SHARD,
    MGET_SHARD,
    QUERY,
    FETCH_ID,
    CAN_MATCH,
    FREE_CONTEXT,
    broadcast::REFRESH_SHARD,
    broadcast::FLUSH_SHARD,
    close::CLOSE_SHARD,
    stats::STATS_NODE,
];

/// The write lane's threads waiting, at most: Java's `write` pool queues
/// up to 10,000, but each waiting frame here is held whole in the
/// transport budget, so fewer wait and the rest are rejected sooner.
pub(crate) const WRITE_QUEUE: usize = 1_024;

/// The write lane's threads: as many as the REST server's blocking workers.
/// Java sizes its `write` pool one thread a core because a Java write blocks
/// only for a translog fsync; a write here holds its thread until its log
/// window is written (100 ms by default), so one thread a core let only that
/// many shard bulks of the whole member share a window, and the member sat
/// idle while bulks queued. A waiting write is already bounded by its frame
/// in the transport budget, queued or running, so more threads hold no more
/// memory than the queue already may.
pub(crate) const WRITE_WORKERS: usize = 128;

/// The shard bulks', refreshes' and flushes' transport lane: `workers`
/// threads and `queue` waiting, apart from the shared workers. A write may
/// wait on the cluster manager (a dynamic mapping update is acknowledged by
/// the manager, then seen in a newer state, before its writes are logged),
/// and any of them reaching a node that holds no primary yet waits for the
/// state it was routed with; the manager's publications reach the member
/// through the shared workers, so a request waiting there could hold back
/// the state it waits for. A full lane
/// rejects a write (`EsRejectedExecutionException`, 429), as a full Java
/// `write` queue does.
pub(crate) fn write_lane(workers: usize, queue: usize) -> Lane {
    Lane {
        // ALLOC: four action names, once a member.
        actions: vec![
            BULK_SHARD.to_owned(),
            BULK_SHARD_PRIMARY.to_owned(),
            broadcast::REFRESH_SHARD.to_owned(),
            broadcast::FLUSH_SHARD.to_owned(),
        ],
        workers,
        queue,
        header: None,
    }
}

/// The close lane's threads: a close's verify pass may wait for an
/// index's writes in flight, so it runs apart from the shared workers,
/// which carry the publications and follower checks a write in flight may
/// wait on. The first verify of an index waits for its writes; the others
/// then find none.
pub(crate) const CLOSE_WORKERS: usize = 2;

/// The lane `close[s]` runs on, `CLOSE_WORKERS` threads and `queue`
/// waiting.
pub(crate) fn close_lane(queue: usize) -> Lane {
    Lane {
        // ALLOC: one action name, once a member.
        actions: vec![close::CLOSE_SHARD.to_owned()],
        workers: CLOSE_WORKERS,
        queue,
        header: None,
    }
}

/// The lanes the shard actions run on: the write lane and the close lane.
pub(crate) fn lanes() -> Vec<Lane> {
    vec![
        write_lane(WRITE_WORKERS, WRITE_QUEUE),
        close_lane(WRITE_QUEUE),
    ]
}

/// What a member gives the shard bulks beyond the engines: the grower a
/// write's new fields go through, and the applied state a reroute hop
/// waits for. Tests give neither.
#[derive(Default, Clone)]
pub(crate) struct Member {
    pub(crate) grow: Option<Arc<dyn Grow>>,
    pub(crate) hop: Option<Arc<hop::Hop>>,
}

impl Member {
    /// A member's, over its committed state, its transport client and the
    /// states its data plane settles; stopping once its committed state is
    /// closed.
    pub(crate) fn over(
        committed: &Arc<super::committed::Committed>,
        client: &Arc<oss_transport::client::Client>,
        settled: &super::data_plane::Settled,
    ) -> Self {
        let closed = Arc::clone(committed);
        Self {
            grow: Some(grower(committed, client, settled)),
            hop: Some(Arc::new(hop::Hop::new(
                settled,
                Arc::new(move || closed.is_closed()),
            ))),
        }
    }
}

/// Adds the shard-level actions' handlers, answering from `shards`, with
/// what `member` gives the shard bulks.
pub(crate) fn add(handlers: &mut Handlers, shards: Arc<dyn Shards>, member: Member) {
    let primary: Arc<dyn Handler> = Arc::new(write::Primary::new(Arc::clone(&shards), &member));
    handlers.insert(BULK_SHARD_PRIMARY.to_owned(), primary);
    handlers.insert(
        BULK_SHARD.to_owned(),
        Arc::new(write::Reroute::new(Arc::clone(&shards), member.clone())),
    );
    handlers.insert(
        broadcast::REFRESH_SHARD.to_owned(),
        Arc::new(broadcast::Refresh::new(
            Arc::clone(&shards),
            member.hop.clone(),
        )),
    );
    handlers.insert(
        broadcast::FLUSH_SHARD.to_owned(),
        Arc::new(broadcast::Flush::new(
            Arc::clone(&shards),
            member.hop.clone(),
        )),
    );
    handlers.insert(
        close::CLOSE_SHARD.to_owned(),
        Arc::new(close::Close::new(Arc::clone(&shards))),
    );
    handlers.insert(
        stats::STATS_NODE.to_owned(),
        Arc::new(stats::Stats::new(Arc::clone(&shards))),
    );
    handlers.insert(BULK_SHARD_REPLICA.to_owned(), Arc::new(write::Replica));
    handlers.insert(
        GET_SHARD.to_owned(),
        Arc::new(read::Get::new(Arc::clone(&shards))),
    );
    handlers.insert(
        MGET_SHARD.to_owned(),
        Arc::new(read::MultiGet::new(Arc::clone(&shards))),
    );
    search::add(handlers, shards);
}

#[cfg(test)]
mod cluster_growth_tests;
#[cfg(test)]
mod grow_tests;
#[cfg(test)]
mod hop_tests;
#[cfg(test)]
mod lane_tests;
#[cfg(test)]
mod mapping_put_tests;
#[cfg(test)]
mod refuse_tests;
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

#[cfg(test)]
#[path = "search_tests.rs"]
mod search_tests;

#[cfg(test)]
#[path = "search_edge_tests.rs"]
mod search_edge_tests;

#[cfg(test)]
#[path = "aggs_tests.rs"]
mod aggs_tests;

#[cfg(test)]
#[path = "aggs_bucket_tests.rs"]
mod aggs_bucket_tests;
#[cfg(test)]
#[path = "aggs_histogram_tests.rs"]
mod aggs_histogram_tests;
#[cfg(test)]
mod broadcast_tests;
#[cfg(test)]
mod close_tests;
#[cfg(test)]
mod stats_tests;

#[cfg(test)]
#[path = "contexts_tests.rs"]
mod contexts_tests;
