//! Shard allocation while this node leads (ADR 0227): `oss-stock-allocation`'s
//! service with the gateway allocators, behind the leader's `Allocator`.
//!
//! One leadership owns one [`Allocation`]: it is made at the hand-over and
//! dropped at the hand-back, so the gateway's batches never outlive the
//! leadership that asked for them, as Java's `cleanCaches` on becoming and
//! leaving the manager does. It runs on the coordination thread; the leader
//! holds it as a boxed [`Shared`] and `Stand` reaches the same value to send
//! the gateway fetches the rounds ask for and to hand back their answers.
//! The lock is never held across a call into the leader: the leader's
//! rounds take it, and a second lock on one thread would never return. A
//! round that panicked leaves the lock poisoned; the next call goes on with
//! what it left, as the leader goes on after a failed batch.
//!
//! The host's order on applying a state: [`Allocation::applied`] first,
//! then the leader's, since the leader's runs the next batch at once and
//! that batch's round must count from the applied state's delays.
//!
//! What the rounds keep between them:
//!
//! - the unassigned copies' times ([`DelayClock`]), read from the state
//!   handed over (Java's manager counts a copy from when it read the
//!   state), staged by each round that made a state and kept once the
//!   leader applies that state;
//! - the gateway's batches and answers ([`GatewayCache`]), bounded by a byte
//!   budget;
//! - the fetches to send, at most a bound out at once, the rest waiting.
//!   Java sends every fetch at once with no time-out; here a fetch must
//!   come back, answered or failed, to free its slot, so the host gives
//!   each one a deadline: nodes that never answer would otherwise hold
//!   every slot.
//!
//! No disk usage or shard size is known ([`ClusterInfo::empty`]): the disk
//! deciders allow everything, as Java's do with no cluster info.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use oss_stock_allocation::{
    AllocationError, AllocationIds, AllocationService, Clock, ClusterInfo, CopyRef, DelayClock,
    FailedShard, Fetch, FetchAnswer, FetchKind, GatewayCache, Host, Outcome, Randomness, ShardId,
    StaleShard, cluster_settings, next_delayed_allocation,
};
use oss_stock_cluster_state::map::Map;
use oss_stock_cluster_state::routing::IndexRoutingTable;
use oss_stock_cluster_state::routing::shard::RawException;
use oss_stock_cluster_state::{ClusterState, Settings};
use oss_stock_leader::{Allocator, FailedCopy, ShardCopy, TaskFailure};
use oss_transport::stream::Output;

/// Where a leadership's allocation draws from.
pub(crate) struct Sources {
    /// New allocation ids.
    pub(crate) ids: Box<dyn AllocationIds + Send>,
    /// New gateway batch ids.
    pub(crate) batch_ids: Box<dyn AllocationIds + Send>,
    /// The draws rounds shuffle with.
    pub(crate) random: Box<dyn Randomness + Send>,
    /// The wall clock, in milliseconds since the epoch.
    pub(crate) wall_ms: Box<dyn FnMut() -> i64 + Send>,
}

/// The bounds of a leadership's allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Bounds {
    /// About how many bytes of gateway answers are kept.
    pub(crate) answer_bytes: usize,
    /// The most fetches out at once.
    pub(crate) fetches: usize,
}

/// One leadership's allocation.
pub(crate) struct Allocation {
    service: AllocationService,
    node_settings: Settings,
    gateway: GatewayCache,
    delays: DelayClock,
    staged: Option<Staged>,
    ids: Box<dyn AllocationIds + Send>,
    random: Box<dyn Randomness + Send>,
    wall_ms: Box<dyn FnMut() -> i64 + Send>,
    waiting: VecDeque<Fetch>,
    /// The fetches out, at most `cap`.
    out: Vec<FetchKey>,
    cap: usize,
    reroute: bool,
    /// Rounds run, for the tests.
    #[cfg(test)]
    runs: u64,
}

/// The delays of a round's state, until the leader applies that state.
struct Staged {
    /// The routing the round made: the delays are taken only with it.
    routing: Map<String, Arc<IndexRoutingTable>>,
    delays: DelayClock,
}

/// A fetch out, as its answer names it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FetchKey {
    node: String,
    kind: FetchKind,
    batch: String,
    round: u64,
}

impl FetchKey {
    fn of(fetch: &Fetch) -> Self {
        Self {
            node: fetch.node.clone(),
            kind: fetch.kind,
            batch: fetch.batch.clone(),
            round: fetch.round,
        }
    }
}

/// The leader's handle on the leadership's [`Allocation`].
pub(crate) struct Shared(pub(crate) Arc<Mutex<Allocation>>);

impl Allocation {
    /// The allocation of a leadership handed `state` at `now_ms`, under
    /// the node's settings.
    pub(crate) fn new(
        node_settings: Settings,
        bounds: Bounds,
        sources: Sources,
        state: &ClusterState,
        now_ms: u64,
    ) -> Self {
        let delays = DelayClock::read(state, nanos(now_ms)).unwrap_or_else(|error| {
            let error = error.to_string();
            oss_obs::warn!(
                "stock leader counts delays from its first round",
                error = &error
            );
            DelayClock::new()
        });
        let Sources {
            ids,
            batch_ids,
            random,
            wall_ms,
        } = sources;
        Self {
            service: AllocationService::new(node_settings.clone()),
            node_settings,
            gateway: GatewayCache::new(bounds.answer_bytes, batch_ids),
            delays,
            staged: None,
            ids,
            random,
            wall_ms,
            waiting: VecDeque::new(),
            out: Vec::new(),
            cap: bounds.fetches.max(1),
            reroute: false,
            #[cfg(test)]
            runs: 0,
        }
    }

    /// The fetches to send now: the waiting ones, up to the bound of
    /// fetches out. Each one sent is answered once, with
    /// [`Allocation::answered`].
    pub(crate) fn sendable(&mut self) -> Vec<Fetch> {
        let room = self
            .cap
            .saturating_sub(self.out.len())
            .min(self.waiting.len());
        // ALLOC: at most the bound of fetches out.
        let sent: Vec<Fetch> = self.waiting.drain(..room).collect();
        // ALLOC: at most the bound of fetches out, kept until answered.
        self.out.extend(sent.iter().map(FetchKey::of));
        sent
    }

    /// A sent fetch came back: whether to reroute
    /// (`async_shard_batch_fetch`, `HIGH`), as Java's fetch listener does
    /// after each answer to a batch it still has. An answer to a fetch not
    /// out (a second answer, or one an earlier leadership sent) is dropped.
    pub(crate) fn answered(&mut self, fetch: &Fetch, answer: FetchAnswer) -> bool {
        let key = FetchKey::of(fetch);
        let Some(at) = self.out.iter().position(|k| *k == key) else {
            return false;
        };
        self.out.swap_remove(at);
        self.gateway.answer(fetch, answer)
    }

    /// A sent fetch never left: the host had no room to send it. It waits
    /// again, first in line, with no answer and no reroute.
    pub(crate) fn unsent(&mut self, fetch: Fetch) {
        let key = FetchKey::of(&fetch);
        if let Some(at) = self.out.iter().position(|k| *k == key) {
            self.out.swap_remove(at);
            self.waiting.push_front(fetch);
        }
    }

    /// Queues `fetch` as a round would.
    #[cfg(test)]
    pub(crate) fn queue_fetch(&mut self, fetch: Fetch) {
        self.waiting.push_back(fetch);
    }

    /// The rounds run so far.
    #[cfg(test)]
    pub(crate) fn runs(&self) -> u64 {
        self.runs
    }

    /// Whether a round since the last call asked for another reroute
    /// (`async_shard_batch_fetch`, `HIGH`), as Java's gateway does once
    /// data came back with failed or ignored nodes. The host asks at once:
    /// the reroute task runs after the round in flight and its publication,
    /// as Java's batched reroute service's does.
    pub(crate) fn take_reroute(&mut self) -> bool {
        std::mem::take(&mut self.reroute)
    }

    /// The leader applied `state`, at `now_ms`: the delays of the round
    /// that made it are kept. Delays staged for a state the leader never
    /// applied (its publication refused for room, say) are dropped, and
    /// the delays kept stay. Returns [`Allocation::next_delayed`].
    pub(crate) fn applied(&mut self, state: &ClusterState, now_ms: u64) -> Option<u64> {
        if let Some(staged) = self.staged.take()
            && staged.routing == state.routing_table.indices
        {
            self.delays = staged.delays;
        }
        self.next_delayed(state, now_ms)
    }

    /// When the next delayed copy of `state` may be allocated, on the
    /// host's clock; then the host reroutes, reason `assign delayed
    /// unassigned shards`, at `NORMAL`. The host asks again after that
    /// reroute when it made no state, as Java's `DelayedAllocationService`
    /// schedules again after a round that changed nothing.
    pub(crate) fn next_delayed(&self, state: &ClusterState, now_ms: u64) -> Option<u64> {
        // ALLOC: the node's settings with the state's over them, once per
        // applied state.
        let settings = cluster_settings(&self.node_settings, &state.metadata);
        let now = nanos(now_ms);
        match next_delayed_allocation(state, &settings, &self.delays, now, now) {
            Ok(next) => next.map(|left| {
                let left_ms = u64::try_from(left).unwrap_or_default().div_ceil(1_000_000);
                now_ms.saturating_add(left_ms)
            }),
            Err(error) => {
                let error = error.to_string();
                oss_obs::warn!(
                    "stock leader cannot time delayed allocation",
                    error = &error
                );
                None
            }
        }
    }

    /// The shards whose data is being fetched
    /// (`getNumberOfInFlightFetches`).
    pub(crate) fn in_flight(&self) -> usize {
        self.gateway.in_flight()
    }

    /// The fetches out, the answer bytes kept and the nodes left out of a
    /// batch for the budget, for the host's log.
    pub(crate) fn gateway_load(&self) -> (usize, usize, usize) {
        (
            self.out.len(),
            self.gateway.bytes(),
            self.gateway.refused_nodes(),
        )
    }

    /// Runs one round at `now_ms` over `delays`, or the delays kept.
    fn run(
        &mut self,
        delays: Option<&DelayClock>,
        now_ms: u64,
        run: impl FnOnce(&AllocationService, &mut Host<'_>) -> Result<Outcome, AllocationError>,
    ) -> Result<Outcome, TaskFailure> {
        #[cfg(test)]
        {
            self.runs = self.runs.saturating_add(1);
        }
        let clock = Clock {
            nanos: nanos(now_ms),
            millis: (self.wall_ms)(),
        };
        let mut host = Host {
            delays: delays.unwrap_or(&self.delays),
            clock: &clock,
            ids: &mut *self.ids,
            random: &mut *self.random,
            gateway: &mut self.gateway,
            cluster_info: ClusterInfo::empty(),
        };
        run(&self.service, &mut host).map_err(failure)
    }

    /// Runs one round and keeps what it left for later: its fetches, its
    /// delays (until its state is applied) and its ask for another reroute.
    fn round(
        &mut self,
        now_ms: u64,
        run: impl FnOnce(&AllocationService, &mut Host<'_>) -> Result<Outcome, AllocationError>,
    ) -> Result<Option<ClusterState>, TaskFailure> {
        let outcome = self.run(None, now_ms, run)?;
        Ok(self.keep(outcome, None))
    }

    /// Keeps what a round left; `earlier` is a state an earlier round of
    /// the same batch made, which the round started from.
    fn keep(&mut self, outcome: Outcome, earlier: Option<ClusterState>) -> Option<ClusterState> {
        // ALLOC: the round's fetches, one per node and batch it asked,
        // until sent.
        self.waiting.extend(outcome.fetches);
        self.reroute |= outcome.reroute;
        let state = outcome.state.or(earlier);
        self.staged = state.as_ref().map(|state| Staged {
            // ALLOC: one pointer per index of the state, until applied.
            routing: state.routing_table.indices.clone(),
            delays: outcome.delays,
        });
        state
    }
}

impl Allocator for Shared {
    fn adapt_auto_expand_replicas(
        &mut self,
        state: &ClusterState,
        now_ms: u64,
    ) -> Result<Option<ClusterState>, TaskFailure> {
        let mut this = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let clock = Clock {
            nanos: nanos(now_ms),
            millis: (this.wall_ms)(),
        };
        this.service
            .adapt_auto_expand_replicas(state, &this.delays, &clock)
            .map_err(failure)
    }

    fn disassociate_dead_nodes(
        &mut self,
        state: &ClusterState,
        _reason: &str,
        now_ms: u64,
    ) -> Result<Option<ClusterState>, TaskFailure> {
        let mut this = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let left = this.run(None, now_ms, |service, host| {
            service.disassociate_dead_nodes(state, host)
        })?;
        let Outcome {
            state: left,
            delays,
            fetches,
            reroute,
        } = left;
        // ALLOC: a disassociation asks no fetch; kept as any round's.
        this.waiting.extend(fetches);
        this.reroute |= reroute;
        let base = left.as_ref().unwrap_or(state);
        // The reroute runs over the disassociation's delays: a reroute that
        // changes nothing hands back the delays it was given, which must
        // know the copies just disassociated.
        let routed = this.run(Some(&delays), now_ms, |service, host| {
            service.reroute(base, host)
        })?;
        Ok(this.keep(routed, left))
    }

    fn reroute(
        &mut self,
        state: &ClusterState,
        _reason: &str,
        now_ms: u64,
    ) -> Result<Option<ClusterState>, TaskFailure> {
        let mut this = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        this.round(now_ms, |service, host| service.reroute(state, host))
    }

    fn apply_started_shards(
        &mut self,
        state: &ClusterState,
        started: &[ShardCopy],
        now_ms: u64,
    ) -> Result<Option<ClusterState>, TaskFailure> {
        // ALLOC: one copy per started copy of the batch.
        let copies: Vec<CopyRef> = started.iter().map(copy_ref).collect();
        let mut this = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        this.round(now_ms, |service, host| {
            service.apply_started_shards(state, &copies, host)
        })
    }

    fn apply_failed_shards(
        &mut self,
        state: &ClusterState,
        failed: &[FailedCopy],
        stale: &[ShardCopy],
        now_ms: u64,
    ) -> Result<Option<ClusterState>, TaskFailure> {
        // ALLOC: one entry per failed copy of the batch.
        let failed: Vec<FailedShard> = failed.iter().map(failed_shard).collect();
        // ALLOC: one entry per stale copy of the batch.
        let stale: Vec<StaleShard> = stale
            .iter()
            .map(|c| StaleShard {
                shard: ShardId::new(&c.index, c.shard),
                allocation_id: c.allocation_id.clone(),
            })
            .collect();
        let mut this = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        this.round(now_ms, |service, host| {
            service.apply_failed_shards(state, &failed, &stale, host)
        })
    }
}

/// The host's milliseconds as the nanos a round counts in.
fn nanos(ms: u64) -> i64 {
    i64::try_from(ms.saturating_mul(1_000_000)).unwrap_or(i64::MAX)
}

fn copy_ref(copy: &ShardCopy) -> CopyRef {
    CopyRef {
        shard: ShardId::new(&copy.index, copy.shard),
        allocation_id: copy.allocation_id.clone(),
    }
}

fn failed_shard(failed: &FailedCopy) -> FailedShard {
    FailedShard {
        copy: copy_ref(&failed.copy),
        message: failed.message.clone(),
        failure: failed.failure.as_ref().and_then(raw_exception),
        mark_as_stale: failed.mark_as_stale,
        node: failed.node.clone(),
    }
}

/// A request's failure as the routing table keeps it: from the presence
/// flag on, the bytes it was read from (or written again when built here).
/// One that cannot be written is left out, and logged.
fn raw_exception(failure: &oss_stock_wire::exception::WireException) -> Option<RawException> {
    let mut bytes = Vec::new();
    // ALLOC: one exception's bytes, already bounded by the request's.
    let written = failure.write(&mut Output::new(&mut bytes, usize::MAX));
    if let Err(error) = written {
        let error = error.to_string();
        oss_obs::warn!(
            "stock leader keeps a shard failure without its exception",
            error = &error
        );
        return None;
    }
    Some(RawException {
        bytes,
        summary: failure.exception.clone(),
    })
}

/// A refused round as the task failure its batch gets, named as Java's
/// exception where Java throws one.
fn failure(error: AllocationError) -> TaskFailure {
    match error {
        AllocationError::IndexNotFound { index } => TaskFailure::Exception {
            exception: "IndexNotFoundException",
            message: format!("no such index [{index}]"),
        },
        AllocationError::Setting { message, .. } => TaskFailure::Exception {
            exception: "IllegalArgumentException",
            message,
        },
        other => TaskFailure::Refused(other.to_string()),
    }
}

#[path = "allocation_fetch.rs"]
mod fetch;
pub(crate) use fetch::{answer_of, fetch_request};

#[cfg(test)]
#[path = "allocation_tests.rs"]
pub(super) mod tests;
