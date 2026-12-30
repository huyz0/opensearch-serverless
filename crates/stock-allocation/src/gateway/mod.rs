//! The gateway allocators: copies whose data may already be on a node
//! (a primary recovering from its own store, a replica that was assigned
//! before) wait until every data node has said what it holds, then go
//! where that data is.
//!
//! Ported from 3.10.0's batch mode, the stock default
//! (`cluster.allocator.existing_shards_allocator.batch_enabled`):
//! `server/src/main/java/org/opensearch/gateway/ShardsBatchGatewayAllocator.java`
//! with `PrimaryShardBatchAllocator.java` and `PrimaryShardAllocator.java`.
//! Sans-IO: the host keeps the [`GatewayCache`] between rounds, sends the
//! [`Fetch`]es a round returns with `oss-stock-wire`'s batch requests, puts
//! each answer back with [`GatewayCache::answer`], and reroutes when that
//! says so, as Java's fetch listener does after every answer.

mod batches;
mod fetch;
mod primary;
mod recoveries;
mod replica;
mod run;

use std::collections::{HashMap, HashSet};

use oss_stock_wire::gateway::{NodeGatewayStartedShardsBatch, NodeStoreFilesMetadataBatch};
use oss_stock_wire::shard::ShardId as WireShardId;
use oss_transport::exception::{ExceptionKind, RemoteException};

pub(crate) use self::run::{allocate_existing, applied_failed, applied_started};

use self::fetch::{Answer, Fetcher};
use crate::copy::{Copy, ShardId};
use crate::ids::AllocationIds;
use crate::java_order::{HashOrder, Table};

/// Which fetch a batch makes: a primary's started-shard states or a
/// replica's store files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FetchKind {
    /// `internal:gateway/local/started_shards_batch`.
    Started,
    /// `internal:cluster/nodes/indices/shard/store/batch`.
    Store,
}

/// A request a round asks the host to send to one data node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetch {
    /// The node to ask.
    pub node: String,
    /// Which request.
    pub kind: FetchKind,
    /// The batch it is for.
    pub batch: String,
    /// The fetching round it belongs to; its answer must carry it back.
    pub round: u64,
    /// The batch's shards and each one's custom data path, in Java's
    /// order; shared by the batch's requests to every node.
    pub shards: std::sync::Arc<[(WireShardId, String)]>,
}

/// What came back for a [`Fetch`].
#[derive(Debug, Clone)]
pub enum FetchAnswer {
    /// A primary's batch answered.
    Started(NodeGatewayStartedShardsBatch),
    /// A replica's batch answered.
    Store(NodeStoreFilesMetadataBatch),
    /// The node failed to answer; see [`retryable`].
    Failed {
        /// Whether the node is asked again (rejected or timed out).
        retryable: bool,
    },
}

/// `AsyncShardFetchCache.retryableException` of the node failure's cause
/// as `ExceptionsHelper.unwrapCause` unwraps it: a rejection or a
/// timeout, under wrapper exceptions only, is worth asking again.
pub fn retryable(cause: &RemoteException) -> bool {
    // The registry ids of the `OpenSearchWrapperException`s: search (36),
    // remote transport (103), send request (58), index creation (15),
    // general script (25), recover files (42), broadcast shard (18),
    // ingest processor (157), search pipeline (170), ingestion engine (176).
    const WRAPPERS: [i32; 10] = [36, 103, 58, 15, 25, 42, 18, 157, 170, 176];
    let mut at = cause;
    // Java gives up unwrapping after ten levels.
    for _ in 0..10 {
        match (&at.kind, at.cause.as_deref()) {
            (Some(ExceptionKind::OpenSearch(id)), Some(inner)) if WRAPPERS.contains(id) => {
                at = inner;
            }
            _ => break,
        }
    }
    matches!(
        at.kind,
        // ReceiveTimeoutTransportException, OpenSearchTimeoutException,
        // OpenSearchRejectedExecutionException.
        Some(ExceptionKind::OpenSearch(83 | 118) | ExceptionKind::Jdk(18))
    )
}

/// What a gateway allocator decided for one copy (`AllocateUnassignedDecision`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Decided {
    /// `NOT_TAKEN`: the balancer places it.
    NotTaken,
    /// `yes`: on this node, under this allocation id or a new one.
    Yes {
        node: String,
        allocation_id: Option<String>,
    },
    /// `no` or `throttle`: ignored with this `AllocationStatus`.
    Ignore(u8),
}

/// One shard of a batch (`ShardEntry`): its latest routing and data path.
#[derive(Debug, Clone)]
struct BatchShard {
    copy: Copy,
    data_path: String,
}

/// A batch of shards fetched together (`ShardsBatch`).
#[derive(Debug, Clone)]
struct Batch {
    id: String,
    /// The shards in the order Java's `HashMap<ShardId, _>` holds them.
    order: HashOrder<ShardId>,
    shards: HashMap<ShardId, BatchShard>,
    fetch: Fetcher,
}

impl Batch {
    fn remove(&mut self, shard: &ShardId) {
        self.order.remove(shard);
        self.shards.remove(shard);
        self.fetch.clear_shard(shard);
    }
}

/// The batches of one kind, by id in `ConcurrentHashMap` order.
#[derive(Debug, Clone)]
struct Batches {
    order: HashOrder<String>,
    by_id: HashMap<String, Batch>,
}

impl Default for Batches {
    fn default() -> Self {
        Self {
            order: HashOrder::new(Table::Concurrent),
            by_id: HashMap::new(),
        }
    }
}

impl Batches {
    fn ids(&self) -> Vec<String> {
        self.order.ordered().into_iter().cloned().collect()
    }

    /// The batch holding `shard`; a shard is in one batch of a kind at most.
    fn batch_of(&self, shard: &ShardId) -> Option<String> {
        self.by_id
            .values()
            .find(|b| b.shards.contains_key(shard))
            .map(|b| b.id.clone())
    }

    /// `safelyRemoveShardFromBatch`, then `deleteBatchIfEmpty`.
    fn remove_shard(&mut self, shard: &ShardId) {
        if let Some(id) = self.batch_of(shard) {
            if let Some(batch) = self.by_id.get_mut(&id) {
                batch.remove(shard);
            }
            self.drop_if_empty(&id);
        }
    }

    fn drop_if_empty(&mut self, id: &str) {
        if self.by_id.get(id).is_some_and(|b| b.shards.is_empty()) {
            self.by_id.remove(id);
            self.order.remove(&id.to_owned());
        }
    }

    fn add(&mut self, batch: Batch) {
        self.order
            .insert(crate::java_hash::string_hash(&batch.id), batch.id.clone());
        // ALLOC: one batch per batch size of unassigned copies.
        self.by_id.insert(batch.id.clone(), batch);
    }

    fn bytes(&self) -> usize {
        self.by_id
            .values()
            .fold(0, |sum, b| sum.saturating_add(b.fetch.bytes()))
    }
}

/// What the gateway allocators keep between rounds: the batches, each
/// node's answers, and the data nodes last seen. The host owns it, lends
/// it to every round while it leads, and calls [`GatewayCache::clean`]
/// when it stops leading. Batch ids must not repeat across caches a host
/// keeps one after another, or a late answer to the old cache's fetch
/// could land in the new one's batch of the same id: draw them as Java
/// does, at random.
pub struct GatewayCache {
    started: Batches,
    store: Batches,
    /// The ephemeral ids of the data nodes the last round saw.
    last_seen: HashSet<String>,
    budget: usize,
    /// Where new batch ids come from (`UUIDs.base64UUID` in Java).
    batch_ids: Box<dyn AllocationIds + Send>,
    /// The fetches the last round asked for, until the host takes them.
    outbox: Vec<Fetch>,
    /// Whether the last round asked for another reroute.
    reroute: bool,
}

impl GatewayCache {
    /// An empty cache whose answers may hold about `budget` bytes (an
    /// answer past it counts as a node that failed), naming its batches
    /// from `batch_ids`. The order batches are tried in follows their ids'
    /// hashes, as Java's `ConcurrentHashMap` of them does.
    pub fn new(budget: usize, batch_ids: Box<dyn AllocationIds + Send>) -> Self {
        Self {
            started: Batches::default(),
            store: Batches::default(),
            last_seen: HashSet::new(),
            budget,
            batch_ids,
            outbox: Vec::new(),
            reroute: false,
        }
    }

    /// `processAsyncFetch` for one node: keep its answer to `fetch` (or
    /// note its failure). Returns whether to reroute, as Java's listener
    /// does after every answer to a batch it still has. An answer of the
    /// other kind, or from another node, is dropped and the node stays
    /// asked. An answer that would pass the budget leaves its node out of
    /// the batch until [`GatewayCache::clean`] (see
    /// [`GatewayCache::refused_nodes`]).
    pub fn answer(&mut self, fetch: &Fetch, answer: FetchAnswer) -> bool {
        let used = self.bytes();
        let budget = self.budget;
        let batches = match fetch.kind {
            FetchKind::Started => &mut self.started,
            FetchKind::Store => &mut self.store,
        };
        let Some(batch) = batches.by_id.get_mut(&fetch.batch) else {
            return false;
        };
        let answers: Vec<(ShardId, Answer)> = match (fetch.kind, answer) {
            (_, FetchAnswer::Failed { retryable }) => {
                batch.fetch.failed(&fetch.node, fetch.round, retryable);
                return true;
            }
            (FetchKind::Started, FetchAnswer::Started(r)) if r.node.id == fetch.node => r
                .shards
                .into_iter()
                .filter_map(|(s, a)| Some((shard_of(&s), Answer::Started(Box::new(a?)))))
                .collect(),
            (FetchKind::Store, FetchAnswer::Store(r)) if r.node.id == fetch.node => r
                .shards
                .into_iter()
                .filter_map(|(s, a)| Some((shard_of(&s), Answer::Store(Box::new(a?)))))
                .collect(),
            _ => return false,
        };
        let bytes = answers
            .iter()
            .fold(0usize, |sum, (_, a)| sum.saturating_add(a.bytes()));
        if used.saturating_add(bytes) > budget {
            batch.fetch.refused(&fetch.node, fetch.round);
            return true;
        }
        let shards = &batch.shards;
        batch
            .fetch
            .answered(&fetch.node, fetch.round, answers, |s| {
                shards.contains_key(s)
            });
        true
    }

    /// About how many bytes of answers the cache keeps, the figure held
    /// against its budget.
    pub fn bytes(&self) -> usize {
        self.started.bytes().saturating_add(self.store.bytes())
    }

    /// How many nodes are left out of some batch because their answer
    /// would have passed the budget: a host may raise the budget and
    /// [`GatewayCache::clean`].
    pub fn refused_nodes(&self) -> usize {
        [&self.started, &self.store]
            .into_iter()
            .flat_map(|b| b.by_id.values())
            .fold(0usize, |sum, b| sum.saturating_add(b.fetch.refused_nodes()))
    }

    /// A round that failed sends nothing: the nodes it asked are asked
    /// again by the next round, and fetches already out stay awaited.
    pub(crate) fn unsent(&mut self) {
        for fetch in std::mem::take(&mut self.outbox) {
            let batches = match fetch.kind {
                FetchKind::Started => &mut self.started,
                FetchKind::Store => &mut self.store,
            };
            if let Some(batch) = batches.by_id.get_mut(&fetch.batch) {
                batch.fetch.unask(&fetch.node, fetch.round);
            }
        }
        self.reroute = false;
    }

    /// `cleanCaches`: forget every batch and answer, as Java does when
    /// the cluster manager changes.
    pub fn clean(&mut self) {
        self.started = Batches::default();
        self.store = Batches::default();
        self.outbox.clear();
        self.reroute = false;
    }

    /// The fetches and the reroute a round asked for, handed to its
    /// outcome.
    pub(crate) fn take_requests(&mut self) -> (Vec<Fetch>, bool) {
        (
            std::mem::take(&mut self.outbox),
            std::mem::take(&mut self.reroute),
        )
    }

    /// `getNumberOfInFlightFetches`: the nodes still asked, counted once
    /// per shard of their batch (cluster health's in-flight fetches).
    pub fn in_flight(&self) -> usize {
        [&self.started, &self.store]
            .into_iter()
            .flat_map(|b| b.by_id.values())
            .fold(0usize, |sum, b| {
                sum.saturating_add(b.fetch.in_flight().saturating_mul(b.shards.len()))
            })
    }
}

fn shard_of(wire: &WireShardId) -> ShardId {
    ShardId {
        index: oss_stock_cluster_state::routing::Index {
            name: wire.index.name.clone(),
            uuid: wire.index.uuid.clone(),
        },
        id: wire.id,
    }
}

impl std::fmt::Debug for GatewayCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GatewayCache")
            .field("started", &self.started)
            .field("store", &self.store)
            .field("budget", &self.budget)
            .field("outbox", &self.outbox)
            .finish_non_exhaustive()
    }
}
