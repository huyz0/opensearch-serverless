//! Shard allocation while this node leads (ADR 0227): `oss-stock-allocation`'s
//! service with the gateway allocators, behind the leader's `Allocator`.
//!
//! One leadership owns one [`Allocation`]: it is made at the hand-over and
//! dropped at the hand-back, so the gateway's batches never outlive the
//! leadership that asked for them, as Java's `cleanCaches` on becoming and
//! leaving the manager does. It runs on the coordination thread; the leader
//! holds it as a boxed [`Shared`] and `Stand` reaches the same value to send
//! the gateway fetches the rounds ask for and to hand back their answers.
//!
//! What the rounds keep between them:
//!
//! - the unassigned copies' times ([`DelayClock`]), staged by each round
//!   that made a state and kept once the leader applied a state;
//! - the gateway's batches and answers ([`GatewayCache`]), bounded by a byte
//!   budget;
//! - the fetches to send, at most `cap` out at once, the rest waiting.
//!
//! No disk usage or shard size is known ([`ClusterInfo::empty`]): the disk
//! deciders allow everything, as Java's do with no cluster info.

// The leader hand-over in `Stand` is what builds an allocation; until it
// lands, only the tests do.
#![cfg_attr(not(test), allow(dead_code))]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use oss_stock_allocation::gateway::retryable;
use oss_stock_allocation::{
    AllocationError, AllocationIds, AllocationService, Clock, ClusterInfo, CopyRef, DelayClock,
    FailedShard, Fetch, FetchAnswer, FetchKind, GatewayCache, Host, Outcome, Randomness, ShardId,
    StaleShard, next_delayed_allocation,
};
use oss_stock_cluster_state::routing::shard::RawException;
use oss_stock_cluster_state::{ClusterState, Settings};
use oss_stock_leader::{Allocator, FailedCopy, ShardCopy, TaskFailure};
use oss_stock_wire::gateway::{BatchRequest, actions};
use oss_stock_wire::gateway::{NodeGatewayStartedShardsBatch, NodeStoreFilesMetadataBatch};
use oss_transport::exception::RemoteException;
use oss_transport::stream::{Input, Output, TaskId};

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
    staged: Option<DelayClock>,
    ids: Box<dyn AllocationIds + Send>,
    random: Box<dyn Randomness + Send>,
    wall_ms: Box<dyn FnMut() -> i64 + Send>,
    /// The host's time the leadership began: a copy whose time no round
    /// saw counts as unassigned since then.
    since_ms: u64,
    waiting: VecDeque<Fetch>,
    out: usize,
    cap: usize,
    reroute: bool,
}

/// The leader's handle on the leadership's [`Allocation`].
pub(crate) struct Shared(pub(crate) Arc<Mutex<Allocation>>);

impl Allocation {
    /// The allocation of a leadership that began at `now_ms`, under the
    /// node's settings.
    pub(crate) fn new(
        node_settings: Settings,
        bounds: Bounds,
        sources: Sources,
        now_ms: u64,
    ) -> Self {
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
            delays: DelayClock::new(),
            staged: None,
            ids,
            random,
            wall_ms,
            since_ms: now_ms,
            waiting: VecDeque::new(),
            out: 0,
            cap: bounds.fetches.max(1),
            reroute: false,
        }
    }

    /// The fetches to send now: the waiting ones, up to the bound of
    /// fetches out. Each one sent is answered once, with
    /// [`Allocation::answered`].
    pub(crate) fn sendable(&mut self) -> Vec<Fetch> {
        let room = self.cap.saturating_sub(self.out).min(self.waiting.len());
        self.out = self.out.saturating_add(room);
        // ALLOC: at most the bound of fetches out.
        self.waiting.drain(..room).collect()
    }

    /// A sent fetch came back: whether to reroute
    /// (`async_shard_batch_fetch`, `HIGH`), as Java's fetch listener does after each answer to a
    /// batch it still has.
    pub(crate) fn answered(&mut self, fetch: &Fetch, answer: FetchAnswer) -> bool {
        self.out = self.out.saturating_sub(1);
        self.gateway.answer(fetch, answer)
    }

    /// Whether a round since the last call asked for another reroute
    /// (`async_shard_batch_fetch`, `HIGH`), as Java's gateway does once data came
    /// back with failed or ignored nodes. The host asks at once: the
    /// reroute task runs after the round in flight, as Java's batched
    /// reroute service's does.
    pub(crate) fn take_reroute(&mut self) -> bool {
        std::mem::take(&mut self.reroute)
    }

    /// The leader applied `state`, at `now_ms`: the delays of the round
    /// that made it are kept. Returns when the next delayed copy may be
    /// allocated, on the host's clock; then the host reroutes with
    /// `assign delayed unassigned shards` at `NORMAL`.
    pub(crate) fn applied(&mut self, state: &ClusterState, now_ms: u64) -> Option<u64> {
        if let Some(staged) = self.staged.take() {
            self.delays = staged;
        }
        let settings = cluster_settings(&self.node_settings, state);
        let next = next_delayed_allocation(
            state,
            &settings,
            &self.delays,
            nanos(self.since_ms),
            nanos(now_ms),
        );
        match next {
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

    /// The fetches out, the answer bytes kept and the nodes left out of a
    /// batch for the budget, for the host's log.
    pub(crate) fn gateway_load(&self) -> (usize, usize, usize) {
        (self.out, self.gateway.bytes(), self.gateway.refused_nodes())
    }

    /// Runs one round at `now_ms` over `delays`, or the delays kept.
    fn run(
        &mut self,
        delays: Option<DelayClock>,
        now_ms: u64,
        run: impl FnOnce(&AllocationService, &mut Host<'_>) -> Result<Outcome, AllocationError>,
    ) -> Result<Outcome, TaskFailure> {
        let clock = Clock {
            nanos: nanos(now_ms),
            millis: (self.wall_ms)(),
        };
        let mut host = Host {
            delays: delays.as_ref().unwrap_or(&self.delays),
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
        self.staged = state.is_some().then_some(outcome.delays);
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
        let routed = this.run(Some(delays), now_ms, |service, host| {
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

/// The node's settings, overridden by the persistent cluster settings,
/// overridden by the transient ones (`RoutingAllocation.clusterSettings`).
pub(crate) fn cluster_settings(node: &Settings, state: &ClusterState) -> Settings {
    let mut merged = node.clone();
    for layer in [
        &state.metadata.persistent_settings,
        &state.metadata.transient_settings,
    ] {
        for (key, value) in layer.0.iter() {
            merged.0.insert(key.clone(), value.clone());
        }
    }
    merged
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

/// A request's failure as the routing table keeps it: the presence flag,
/// then the exception's bytes as read (or written again when built here).
fn raw_exception(failure: &oss_stock_wire::exception::WireException) -> Option<RawException> {
    let mut bytes = vec![1u8];
    if failure.raw.is_empty() {
        let mut out = Output::new(&mut bytes, usize::MAX);
        failure.write(&mut out).ok()?;
    } else {
        bytes.extend_from_slice(&failure.raw);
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

/// The action and request of a fetch, written for the transport.
pub(crate) fn fetch_request(fetch: &Fetch) -> (&'static str, BatchRequest) {
    let action = match fetch.kind {
        FetchKind::Started => actions::STARTED_SHARDS_BATCH,
        FetchKind::Store => actions::SHARD_STORE_BATCH,
    };
    let request = BatchRequest {
        parent: TaskId::EMPTY,
        // ALLOC: the batch's shards, once per request sent.
        shards: fetch.shards.to_vec(),
    };
    (action, request)
}

/// What came back for `fetch`: its response bytes read as the fetch's
/// kind of answer, or the node's failure. Bytes that do not read are a
/// failure not asked again, as Java's handler failing to read a response
/// fails the call.
pub(crate) fn answer_of(fetch: &Fetch, response: Result<&[u8], &RemoteException>) -> FetchAnswer {
    let body = match response {
        Ok(body) => body,
        Err(cause) => {
            return FetchAnswer::Failed {
                retryable: retryable(cause),
            };
        }
    };
    let mut input = Input::new(body);
    let read = match fetch.kind {
        FetchKind::Started => {
            NodeGatewayStartedShardsBatch::read(&mut input).map(FetchAnswer::Started)
        }
        FetchKind::Store => NodeStoreFilesMetadataBatch::read(&mut input).map(FetchAnswer::Store),
    };
    read.unwrap_or_else(|error| {
        let error = error.to_string();
        oss_obs::warn!(
            "stock leader cannot read a gateway answer",
            node = fetch.node.as_str(),
            error = &error
        );
        FetchAnswer::Failed { retryable: false }
    })
}

#[cfg(test)]
#[path = "allocation_tests.rs"]
pub(super) mod tests;
