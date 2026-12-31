//! `cluster:monitor/health` (`TransportClusterHealthAction`), served by a
//! leading member from the state it applied, as a Java manager answers a
//! node that forwarded `GET _cluster/health`.
//!
//! A request whose waits already hold, or with no time to wait, is
//! answered at once; one that waits is handed to [`super::health_waits`],
//! which answers it when a later state meets it or its time runs out. A
//! wait for events waits until the leader's queue is empty at the same
//! moment the other waits hold: Java runs a no-op task at the asked
//! priority and then waits for the rest, so under a steady stream of
//! tasks this can time out where Java would answer.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use oss_stock_cluster_state::ClusterState;
use oss_stock_wire::cluster_health::{
    ClusterHealthRequest, ClusterHealthResponse, IndexHealth, ShardHealth, StateHealth,
};
use oss_stock_wire::common::TimeValue;
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::server::{Defer, Handler, Request};
use oss_transport::stream::{Input, Output};

use super::super::committed::Committed;
use super::super::rest::health::compute::{self, Status};
use super::super::rest::health::{Ask, Checked};
use super::health_waits::{Wait, Waits};
use super::{Answering, Unserved};

/// `IllegalArgumentException`'s stream key.
const ILLEGAL_ARGUMENT: i32 = 6;
/// `NodeClosedException`'s registry id.
const NODE_CLOSED: i32 = 9;

/// What a health answer reports of the leader beside the state, set by
/// the driver after each turn of the coordination thread.
#[derive(Debug, Default)]
pub(crate) struct Load {
    pending: AtomicU64,
    waited_ms: AtomicU64,
    in_flight: AtomicU64,
}

impl Load {
    /// Notes `(pending, waited_ms, in_flight)` from [`super::Stand::load`].
    pub(crate) fn set(&self, (pending, waited_ms, in_flight): (usize, u64, usize)) {
        let wide = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
        self.pending.store(wide(pending), Ordering::Release);
        self.waited_ms.store(waited_ms, Ordering::Release);
        self.in_flight.store(wide(in_flight), Ordering::Release);
    }

    /// Tasks pending in the leader's queue.
    pub(crate) fn pending(&self) -> u64 {
        self.pending.load(Ordering::Acquire)
    }

    fn int(value: u64) -> i32 {
        i32::try_from(value).unwrap_or(i32::MAX)
    }
}

/// Answers forwarded health requests while this node leads.
pub(crate) struct HealthCheck {
    pub(crate) mode: Arc<Answering>,
    pub(crate) committed: Arc<Committed>,
    pub(crate) waits: Arc<Waits>,
}

impl Handler for HealthCheck {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        self.answer(request, out, None)
    }

    fn handle_or_defer(
        &self,
        request: &Request<'_>,
        out: &mut Output<'_>,
        mut defer: Defer<'_>,
    ) -> Result<(), RemoteException> {
        self.answer(request, out, Some(&mut defer))
    }
}

impl HealthCheck {
    /// Answers now when nothing is left to wait for, or with no way to
    /// answer later; else hands the request to the waits.
    fn answer(
        &self,
        request: &Request<'_>,
        out: &mut Output<'_>,
        defer: Option<&mut Defer<'_>>,
    ) -> Result<(), RemoteException> {
        let wire = ClusterHealthRequest::read(&mut Input::new(request.message))
            .map_err(|e| illegal(format!("an unreadable health request: {e}")))?;
        let ask = Ask::from_wire(&wire).map_err(illegal)?;
        let star_is_all = Ask::star_is_all(&wire);
        let state = self.leading()?;
        let checked = ask.check(&state, star_is_all).map_err(illegal)?;
        let events = wire.wait_for_events.is_some();
        let settled = !events || self.mode.load.pending() == 0;
        let done = checked.done && settled;
        if done || ask.timeout().is_zero() {
            return write(&state, &checked, !done, &self.mode, out);
        }
        let Some(later) = defer.and_then(|d| d.take()) else {
            return Err(RemoteException::rejected(
                "the Rust cluster manager has no room to hold a health wait",
            ));
        };
        self.waits.add(Wait::new(ask, star_is_all, events, later));
        Ok(())
    }

    /// The applied state while this node leads, else the refusal Java
    /// retries after the next state.
    fn leading(&self) -> Result<Arc<ClusterState>, RemoteException> {
        match (self.mode.get(), self.committed.get()) {
            (Unserved::Leading, Some(state)) => Ok(state),
            _ => Err(not_leading()),
        }
    }
}

/// Writes the answer for `checked` over `state`.
///
/// # Errors
///
/// An answer larger than a transport frame.
pub(crate) fn write(
    state: &ClusterState,
    checked: &Checked,
    timed_out: bool,
    mode: &Answering,
    out: &mut Output<'_>,
) -> Result<(), RemoteException> {
    response(state, checked, timed_out, mode)
        .write(out)
        .map_err(|_| {
            RemoteException::status(
                "the health answer is larger than a transport frame",
                "INTERNAL_SERVER_ERROR",
            )
        })
}

/// `ClusterHealthResponse` for one check.
pub(crate) fn response(
    state: &ClusterState,
    checked: &Checked,
    timed_out: bool,
    mode: &Answering,
) -> ClusterHealthResponse {
    let h = &checked.health;
    let load = &mode.load;
    ClusterHealthResponse {
        // ALLOC: the cluster name, once per answer.
        cluster_name: state.cluster_name.clone(),
        status: status(checked.status),
        state: StateHealth {
            active_primaries: count(h.counts.active_primary),
            active: count(h.counts.active),
            relocating: count(h.counts.relocating),
            initializing: count(h.counts.initializing),
            unassigned: count(h.counts.unassigned),
            nodes: count(h.nodes),
            data_nodes: count(h.data_nodes),
            has_cluster_manager: h.has_manager,
            status: status(h.status),
            // ALLOC: one entry per index of the request, at its level.
            indices: h.indices.iter().map(index).collect(),
            active_shards_percent: h.active_percent,
        },
        pending_tasks: Load::int(load.pending()),
        timed_out,
        in_flight_fetch: Load::int(load.in_flight.load(Ordering::Acquire)),
        delayed_unassigned: count(h.counts.delayed_unassigned),
        task_max_waiting: waited(load.waited_ms.load(Ordering::Acquire)),
    }
}

fn index(i: &compute::IndexHealth) -> IndexHealth {
    IndexHealth {
        // ALLOC: the index name, once per index answered.
        index: i.name.clone(),
        number_of_shards: i32::try_from(i.shards_wanted).unwrap_or(i32::MAX),
        number_of_replicas: i32::try_from(i.replicas_wanted).unwrap_or(i32::MAX),
        active_primaries: count(i.counts.active_primary),
        active: count(i.counts.active),
        relocating: count(i.counts.relocating),
        initializing: count(i.counts.initializing),
        unassigned: count(i.counts.unassigned),
        status: status(i.status),
        // ALLOC: one entry per shard of the index, at the shards level.
        shards: i
            .shards
            .iter()
            .map(|s| ShardHealth {
                shard: s.id,
                status: status(s.status),
                active: count(s.counts.active),
                relocating: count(s.counts.relocating),
                initializing: count(s.counts.initializing),
                unassigned: count(s.counts.unassigned),
                primary_active: s.primary_active,
            })
            .collect(),
    }
}

/// `getMaxTaskWaitTime`: zero milliseconds with nothing waiting, else
/// nanoseconds.
fn waited(ms: u64) -> TimeValue {
    if ms == 0 {
        return TimeValue::millis(0);
    }
    TimeValue {
        duration: i64::try_from(ms.saturating_mul(1_000_000)).unwrap_or(i64::MAX),
        unit: 0,
    }
}

fn count(n: u32) -> i32 {
    i32::try_from(n).unwrap_or(i32::MAX)
}

fn status(s: Status) -> u8 {
    s as u8
}

/// The refusal Java retries after the next state.
pub(super) fn not_leading() -> RemoteException {
    RemoteException {
        kind: Some(ExceptionKind::OpenSearch(NODE_CLOSED)),
        // ALLOC: one message per refused request.
        message: Some("node closed: this node does not lead the cluster".to_owned()),
        complete: true,
        ..RemoteException::default()
    }
}

/// `IllegalArgumentException` with `message`.
pub(super) fn illegal(message: String) -> RemoteException {
    RemoteException {
        kind: Some(ExceptionKind::Jdk(ILLEGAL_ARGUMENT)),
        message: Some(message),
        complete: true,
        ..RemoteException::default()
    }
}

#[cfg(test)]
#[path = "serve_health_tests.rs"]
mod tests;
