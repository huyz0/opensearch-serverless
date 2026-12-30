//! Closing a hybrid or ebs index on a member: the two phases of a stock
//! close on each primary held here, and the copies of a closed index.
//!
//! A stock close puts a block of its own on the index, then asks each
//! primary twice (`indices:admin/close[s]`). The sync pass syncs the translog:
//! a serverless writer acknowledges a write only once it is durable, so
//! there is nothing to do. The verify pass checks the close's block is applied
//! here, then publishes the shard in full and checks, with its writes held
//! back, that every acknowledged write is in its published commit, as a
//! Java primary verifies its max sequence number against the global
//! checkpoint and flushes. Once the block is applied, a write reaching a
//! primary here is refused, as a Java primary's reroute phase refuses it,
//! with the failure the coordinator retries after the next state: it then
//! refuses the write itself, as a Java client expects (the coordinator
//! cannot read a `ClusterBlockException` this node does not write).
//!
//! A write is counted in flight from before it looks for the block until
//! the writer answers it, and the verify pass waits until no write of the
//! index is in flight before it publishes, as a Java primary takes every
//! operation permit: a write counted after the block was applied finds
//! the block and is refused, so none is acknowledged after the verify.
//!
//! An index block (`PUT /<index>/_block/write`) is verified the same way:
//! `indices:admin/block/add[s]` is a verify pass under the block's own
//! uuid, and writes are refused under the write and read-only API blocks
//! as under a close's, so a verified write block leaves every acknowledged
//! write in the published commit.
//!
//! A closed index's copies are routed again, each reported started: a
//! Java data node opens them on a `NoOpEngine`, which takes no write and
//! answers no search. Here a closed copy opens nothing, so its writer's
//! head stays given back (the open copy's close gave it back), and the
//! copy reopens from the bucket like any other when the index opens.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_stock_cluster_state::ClusterState;
use oss_stock_wire::shard::ShardId;
use oss_stock_wire::stats::{CommonStats, CommonStatsFlags};
use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::write::{BulkRequest, BulkResponse};
use oss_transport::exception::RemoteException;

use super::super::shard_actions::{CloseAsk, SearchAsk, Searched, refuse};
use super::engine::{Engine, Prepared};
use super::plan::Assigned;

/// `MetadataIndexStateService.INDEX_CLOSED_BLOCK_ID`: the id of the block
/// a close puts on an index, before it closes and after.
#[cfg(test)]
pub(crate) const INDEX_CLOSED_BLOCK_ID: i32 = 4;

/// `ClusterBlockLevel.WRITE`'s id: a block at this level refuses writes,
/// as a Java primary refuses them (`TransportWriteAction` checks the
/// index's and the cluster's blocks at this level): a close's (4), the
/// API blocks `read_only` (5), `write` (8), `read_only_allow_delete` (12)
/// and the like, however they were set, and a cluster-wide read-only.
/// Here a write that raced the block's apply is refused too, so once a
/// block is verified no write is acknowledged after it.
pub(crate) const WRITE_LEVEL: i32 = 1;

/// How long the verify pass waits for the writes in flight, on the close
/// lane's thread: within a block's request timeout (its `ackTimeout`, 30 s
/// by default) and a close's (a minute).
const DRAIN: Duration = Duration::from_secs(30);

/// The state this member applied last, if any.
pub(crate) type Applied = Arc<dyn Fn() -> Option<Arc<ClusterState>> + Send + Sync>;

/// Publishes a held primary's shard in full and checks nothing it
/// acknowledged is left out, by index uuid and shard number
/// (`WriterRole::verify_published`).
pub(crate) type Publish = Arc<dyn Fn(&str, u32) -> Result<(), String> + Send + Sync>;

/// An engine that closes indices: see the module.
pub(crate) struct Closing {
    inner: Arc<dyn Engine>,
    applied: Applied,
    publish: Publish,
    flight: InFlight,
}

/// The writes in flight, by index name, each with a ticket in the order
/// it entered: a verify waits only for the writes that entered before it,
/// so writes refused after the block cannot starve it.
#[derive(Default)]
struct InFlight {
    state: Mutex<Tickets>,
    idle: Condvar,
}

#[derive(Default)]
struct Tickets {
    next: u64,
    by_index: HashMap<String, BTreeSet<u64>>,
}

/// One write counted in flight until it is dropped.
struct Flying<'a> {
    flight: &'a InFlight,
    index: &'a str,
    ticket: u64,
}

impl InFlight {
    fn enter<'a>(&'a self, index: &'a str) -> Flying<'a> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let ticket = state.next;
        state.next = state.next.saturating_add(1);
        match state.by_index.get_mut(index) {
            Some(tickets) => {
                // ALLOC: one ticket while a write is in flight.
                tickets.insert(ticket);
            }
            None => {
                // ALLOC: the index name, while a write of it is in flight.
                state
                    .by_index
                    .insert(index.to_owned(), BTreeSet::from([ticket]));
            }
        }
        Flying {
            flight: self,
            index,
            ticket,
        }
    }

    /// Waits until no write of `index` that entered before now is in
    /// flight, at most `bound`: whether none is.
    fn wait_idle(&self, index: &str, bound: Duration) -> bool {
        let until = Instant::now().checked_add(bound);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let before = state.next;
        while state
            .by_index
            .get(index)
            .and_then(|tickets| tickets.first())
            .is_some_and(|first| *first < before)
        {
            let left = until.map_or(bound, |u| u.saturating_duration_since(Instant::now()));
            if left.is_zero() {
                return false;
            }
            state = self
                .idle
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }
}

impl Drop for Flying<'_> {
    fn drop(&mut self) {
        let mut state = self
            .flight
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(tickets) = state.by_index.get_mut(self.index) {
            tickets.remove(&self.ticket);
            if tickets.is_empty() {
                state.by_index.remove(self.index);
            }
        }
        self.flight.idle.notify_all();
    }
}

impl Closing {
    /// Closes the indices whose copies `inner` opens, reading blocks from
    /// `applied` and verifying a primary with `publish`.
    pub(crate) fn new(inner: Arc<dyn Engine>, applied: Applied, publish: Publish) -> Self {
        Self {
            inner,
            applied,
            publish,
            flight: InFlight::default(),
        }
    }

    /// Closes the indices `writers` opens, its writer verifying a primary.
    pub(crate) fn over(writers: super::Writers, applied: Applied) -> Self {
        let role = Arc::clone(&writers.role);
        let publish: Publish =
            Arc::new(move |uuid: &str, shard: u32| role.verify_published(uuid, shard));
        Self::new(Arc::new(writers), applied, publish)
    }

    /// Whether the applied state holds a block on `index` with `id` and,
    /// where `uuid` is `Some`, exactly that uuid (`None` matches any).
    fn blocked(&self, index: &str, id: i32, uuid: Option<Option<&str>>) -> bool {
        (self.applied)().is_some_and(|state| {
            state.blocks.indices.get(index).is_some_and(|set| {
                set.as_slice()
                    .iter()
                    .any(|block| block.id == id && uuid.is_none_or(|u| block.uuid.as_deref() == u))
            })
        })
    }

    /// The id of a block the applied state holds on `index`, or on the
    /// whole cluster, at the write level, if any.
    fn write_blocked(&self, index: &str) -> Option<i32> {
        let state = (self.applied)()?;
        let on_index = state.blocks.indices.get(index).map(|set| set.as_slice());
        on_index
            .into_iter()
            .flatten()
            .chain(state.blocks.global.as_slice())
            .find(|block| block.levels.contains(&WRITE_LEVEL))
            .map(|block| block.id)
    }
}

impl Engine for Closing {
    fn open(&self, state: &ClusterState, assigned: &Assigned) -> Result<(), String> {
        if assigned.closed {
            return Ok(());
        }
        self.inner.open(state, assigned)
    }

    fn prepare(&self, state: &ClusterState, assigned: &Assigned) -> Prepared {
        if assigned.closed {
            return Prepared::Ready;
        }
        self.inner.prepare(state, assigned)
    }

    fn promote(&self, state: &ClusterState, assigned: &Assigned) -> Result<(), String> {
        if assigned.closed {
            return Ok(());
        }
        self.inner.promote(state, assigned)
    }

    fn close(&self, shard: &ShardId) {
        self.inner.close(shard);
    }

    fn drop_deleted(&self, shard: &ShardId) {
        self.inner.drop_deleted(shard);
    }

    fn forget_deleted(&self, state: &ClusterState) {
        self.inner.forget_deleted(state);
    }

    fn tidy(&self) {
        self.inner.tidy();
    }

    fn lost(&self) -> Vec<super::engine::Lost> {
        self.inner.lost()
    }

    fn closes_at_once(&self) -> usize {
        self.inner.closes_at_once()
    }

    fn opens_at_once(&self) -> usize {
        self.inner.opens_at_once()
    }

    fn writes(&self, shard: &ShardId) -> Option<bool> {
        self.inner.writes(shard)
    }

    fn bulk(&self, request: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        // ALLOC: the index name, once a bulk.
        let index = request.index.clone();
        let _flying = self.flight.enter(&index);
        if let Some(id) = self.write_blocked(&index) {
            // ALLOC: one message per refused request.
            return Err(refuse::retry_after_next_state(format!(
                "index [{index}] is blocked by [{id}]: it takes no writes"
            )));
        }
        self.inner.bulk(request)
    }

    fn get(&self, request: &GetRequest) -> Result<GetResponse, RemoteException> {
        self.inner.get(request)
    }

    fn search(&self, ask: &SearchAsk<'_>) -> Result<Arc<dyn Searched>, RemoteException> {
        self.inner.search(ask)
    }

    fn refresh(&self, shard: &ShardId) -> Result<(), RemoteException> {
        self.inner.refresh(shard)
    }

    fn verify_close(&self, ask: &CloseAsk) -> Result<(), RemoteException> {
        let shard = &ask.shard;
        if !self.blocked(
            &shard.index.name,
            ask.block_id,
            Some(ask.block_uuid.as_deref()),
        ) {
            let before = if ask.closing {
                "closing"
            } else {
                "verifying the block"
            };
            // ALLOC: one message per refused request.
            return Err(refuse::illegal_state(format!(
                "Index shard [{}][{}] must be blocked by [{}] before {before}",
                shard.index.name, shard.id, ask.block_id
            )));
        }
        if ask.phase1 || !ask.writes {
            // Every write acknowledged here is already durable, and a
            // block that takes writes away is the only one whose verify
            // must leave them all published (Java takes the operation
            // permits for any block).
            return Ok(());
        }
        let what = if ask.closing {
            "close"
        } else {
            "verify its block"
        };
        if !self.flight.wait_idle(&shard.index.name, DRAIN) {
            // ALLOC: one message per refused request.
            return Err(refuse::illegal_state(format!(
                "index shard [{}][{}] cannot {what}: writes still in flight after {} s",
                shard.index.name,
                shard.id,
                DRAIN.as_secs()
            )));
        }
        let number = u32::try_from(shard.id).map_err(|_| refuse::not_held(shard))?;
        (self.publish)(&shard.index.uuid, number).map_err(|why| {
            // ALLOC: one message per refused request.
            refuse::illegal_state(format!(
                "index shard [{}][{}] cannot {what}: {why}",
                shard.index.name, shard.id
            ))
        })
    }

    fn stats(
        &self,
        shard: &ShardId,
        flags: &CommonStatsFlags,
    ) -> Result<CommonStats, RemoteException> {
        self.inner.stats(shard, flags)
    }
}
