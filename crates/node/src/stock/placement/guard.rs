//! Stock copies on this member after the join (spec
//! `docs/specs/stock-placement`).
//!
//! Awareness keeps stock shards off a Rust data node except for an index
//! set to auto-expand to all nodes. Join validation refuses a cluster with
//! such an index left unexcluded, but one can be created after the join.
//! The [`Guard`] thread asks the manager to add the excludes to each such
//! index once it appears (`indices:admin/settings/update`). A stock copy
//! the manager assigned here anyway is failed only once the state shows
//! the excludes, so the manager's next reroute places it elsewhere and the
//! copy spends one of its five allocation retries. An ask that fails on
//! the way (no answer, a lost connection, a manager that has not applied
//! the index yet, or is no longer the manager) is tried again after a
//! second, doubling to 30 s, and never counts as refused. A manager that
//! answers a refusal three times in a row has refused it: the copy is
//! failed at once, the log names the command, and the update is asked again
//! every 30 s. A new manager is asked afresh.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use oss_stock_cluster_state::ClusterState;
use oss_stock_wire::index_settings::{UpdateSettingsRequest, actions};
use oss_stock_wire::shard::ShardId;
use oss_stock_wire::stats::{CommonStats, CommonStatsFlags};
use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::write::{BulkRequest, BulkResponse};
use oss_transport::exception::RemoteException;
use oss_transport::stream::Output;

use super::super::committed::Committed;
use super::super::data_plane::{Assigned, Engine, Prepared, Reporter};
use super::super::shard_actions::{CloseAsk, SearchAsk, Searched};
use super::{INSTALL, Placement, UUID, is_marked, to_all};

/// How long a guard waits for a change before looking again.
const TICK: Duration = Duration::from_secs(1);
/// How long an update asked is left to show in a state before it is asked
/// again.
const ASK_AGAIN: Duration = Duration::from_secs(30);
/// How long after a failed ask it is first tried again: the manager may
/// not yet have applied the state that created the index, which this node
/// already applied, and then answers that the index does not exist. Each
/// further failure doubles it, up to [`ASK_AGAIN`].
const RETRY_FAILED: Duration = Duration::from_secs(1);
/// Refusals answered in a row before the update counts as refused.
const MAX_TRIES: u8 = 3;
/// How long opening a stock copy waits for its index's excludes.
pub(crate) const WAIT_EXCLUDED: Duration = Duration::from_secs(10);
/// Failures a manager answers that say nothing about the update: it has
/// not applied the index yet, or is no longer the manager.
const PASSING: [&str; 4] = [
    "index_not_found_exception",
    "no such index",
    "not_cluster_manager_exception",
    "no longer cluster-manager",
];
/// The largest update request written.
const MAX_REQUEST: usize = 64 * 1024;

/// The failure reason of a stock copy assigned here.
pub(crate) const STOCK_COPY: &str = "a Rust node cannot hold a stock shard copy";

/// What was asked for an index, by UUID.
#[derive(Debug, Clone)]
enum Asked {
    /// Sent at this time; the state does not show it yet.
    Sent(Instant),
    /// Failed: refusals answered in a row, failures in a row, the last at
    /// this time.
    Failed {
        refusals: u8,
        failures: u8,
        at: Instant,
    },
    /// The manager refused it, for this reason, last at this time.
    Refused(String, Instant),
}

impl Asked {
    /// Whether it is time to ask again at `now`.
    fn due(&self, now: Instant) -> bool {
        match self {
            Self::Sent(at) | Self::Refused(_, at) => {
                now.saturating_duration_since(*at) >= ASK_AGAIN
            }
            Self::Failed { failures, at, .. } => {
                let doubled = RETRY_FAILED
                    .checked_mul(1 << u32::from(*failures).saturating_sub(1).min(5))
                    .unwrap_or(ASK_AGAIN);
                now.saturating_duration_since(*at) >= doubled.min(ASK_AGAIN)
            }
        }
    }
}

/// Whether a failed ask's `why` is the manager's own refusal, rather than
/// a failure on the way or a passing one.
fn settles(why: &str) -> bool {
    (why.starts_with("Remote(") || why.starts_with("Unauthorized("))
        && !PASSING.iter().any(|p| why.contains(p))
}

/// The asks made, shared by the thread that makes them and the engine
/// that fails stock copies.
pub(crate) struct Guard {
    placement: Placement,
    committed: Arc<Committed>,
    reporter: Arc<dyn Reporter>,
    asked: Mutex<Asks>,
}

/// The asks made, and the manager they were made to.
#[derive(Default)]
struct Asks {
    manager: Option<String>,
    by_uuid: HashMap<String, Asked>,
}

impl Guard {
    /// A guard for `placement`, reading `committed` and sending through
    /// `reporter`.
    pub(crate) fn new(
        placement: Placement,
        committed: Arc<Committed>,
        reporter: Arc<dyn Reporter>,
    ) -> Arc<Self> {
        Arc::new(Self {
            placement,
            committed,
            reporter,
            asked: Mutex::new(Asks::default()),
        })
    }

    /// Starts the thread that asks for excludes; it is not joined, and
    /// stops within [`TICK`] of the member's applied state closing, which
    /// the data plane does when it stops. A member serving no mode starts
    /// none.
    ///
    /// # Errors
    ///
    /// The thread not starting.
    pub(crate) fn start(self: &Arc<Self>) -> std::io::Result<Option<thread::JoinHandle<()>>> {
        if !self.placement.serves() {
            return Ok(None);
        }
        let guard = Arc::clone(self);
        thread::Builder::new()
            .name("stock-placement".into())
            .spawn(move || guard.run())
            .map(Some)
    }

    fn run(&self) {
        let mut changes = u64::MAX;
        loop {
            let now = Instant::now();
            let seen = self
                .committed
                .wait_change(changes, now.checked_add(TICK).unwrap_or(now));
            if seen.closed {
                return;
            }
            changes = seen.changes;
            if let (Some(state), Some(leader)) = (&seen.state, &seen.leader)
                && state.nodes.cluster_manager.as_deref() == Some(leader.as_str())
            {
                self.ask(state, Instant::now());
            }
        }
    }

    /// Asks `state`'s manager to exclude this node's storage modes from
    /// each unguarded index not asked recently, and forgets the indices
    /// that no longer need it.
    pub(crate) fn ask(&self, state: &ClusterState, now: Instant) {
        let unguarded = self.placement.unguarded(state);
        {
            let mut asks = self.asked();
            if asks.manager != state.nodes.cluster_manager {
                asks.by_uuid.clear();
                asks.manager.clone_from(&state.nodes.cluster_manager);
            }
            // ALLOC: the unguarded indices' UUIDs, a pass.
            let keep: HashSet<&str> = unguarded.iter().map(|(_, u)| u.as_str()).collect();
            asks.by_uuid.retain(|uuid, _| keep.contains(uuid.as_str()));
        }
        for (name, uuid) in unguarded {
            let before = self.asked().by_uuid.get(&uuid).cloned();
            if before.as_ref().is_some_and(|asked| !asked.due(now)) {
                continue;
            }
            let (refusals, failures) = match before {
                Some(Asked::Failed {
                    refusals, failures, ..
                }) => (refusals, failures),
                _ => (0, 0),
            };
            let asked = match self.send(state, &name) {
                Ok(()) => {
                    oss_obs::info!("stock placement exclude asked", index = name.as_str());
                    Asked::Sent(now)
                }
                Err(why) if settles(&why) && refusals.saturating_add(1) >= MAX_TRIES => {
                    oss_obs::warn!(
                        "stock placement exclude refused",
                        index = name.as_str(),
                        why = why.as_str(),
                        fix = INSTALL
                    );
                    Asked::Refused(why, now)
                }
                Err(why) => {
                    oss_obs::info!(
                        "stock placement exclude not yet taken",
                        index = name.as_str(),
                        why = why.as_str()
                    );
                    Asked::Failed {
                        refusals: refusals.saturating_add(u8::from(settles(&why))),
                        failures: failures.saturating_add(1),
                        at: now,
                    }
                }
            };
            // ALLOC: one entry an unguarded index, bounded by the state's indices.
            self.asked().by_uuid.insert(uuid, asked);
        }
    }

    fn send(&self, state: &ClusterState, name: &str) -> Result<(), String> {
        let manager = state
            .nodes
            .cluster_manager
            .as_deref()
            .and_then(|id| state.nodes.nodes.get(id))
            .ok_or_else(|| "no elected manager".to_owned())?;
        let request =
            UpdateSettingsRequest::new(vec![name.to_owned()], self.placement.exclude_settings());
        // ALLOC: one request, at most MAX_REQUEST.
        let mut body = Vec::new();
        request
            .write(&mut Output::new(&mut body, MAX_REQUEST))
            .map_err(|e| e.to_string())?;
        let committed = Arc::clone(&self.committed);
        let give_up = move || committed.is_closed();
        self.reporter
            .send(manager, actions::UPDATE, &body, &give_up)
    }

    /// Why a copy of `assigned`'s index must not open here, or `None` for
    /// a copy of a marked index. A stock copy of an index that does not
    /// auto-expand to all nodes reached this node only because awareness
    /// no longer guards it; one that does is failed once a state shows its
    /// excludes, or at once if the update was refused, or after `wait`
    /// ([`WAIT_EXCLUDED`] in the member). It looks every [`TICK`] while it
    /// waits, so a refusal answered meanwhile is seen.
    pub(crate) fn refusal(
        &self,
        state: &ClusterState,
        assigned: &Assigned,
        wait: Duration,
    ) -> Option<String> {
        let index = state.metadata.indices.get(&assigned.shard.index.name)?;
        // A member holding stock shards holds what the manager places.
        if is_marked(&index.settings) || self.placement.holds_stock() {
            return None;
        }
        if !to_all(&index.settings) {
            return Some(format!(
                "{STOCK_COPY}: [{}] is a stock index and the cluster's awareness list no longer keeps it off this node; run `{INSTALL}`",
                assigned.shard.index.name
            ));
        }
        let uuid = &assigned.shard.index.uuid;
        let deadline = Instant::now()
            .checked_add(wait)
            .unwrap_or_else(Instant::now);
        let mut changes = u64::MAX;
        loop {
            let now = Instant::now();
            let seen = self
                .committed
                .wait_change(changes, now.checked_add(TICK).unwrap_or(now).min(deadline));
            changes = seen.changes;
            let latest = seen.state.as_deref().unwrap_or(state);
            match latest
                .metadata
                .indices
                .iter()
                .map(|(_, i)| i)
                .find(|i| i.settings.get(UUID).is_some_and(|u| u == uuid.as_str()))
            {
                None => {
                    return Some(format!(
                        "{STOCK_COPY}: [{}] was deleted",
                        assigned.shard.index.name
                    ));
                }
                Some(i) if self.placement.missing_exclude(&i.settings).is_none() => {
                    return Some(format!(
                        "{STOCK_COPY}: [{}] now excludes this node's storage attributes, so the manager places the copy elsewhere",
                        assigned.shard.index.name
                    ));
                }
                Some(_) => {}
            }
            if let Some(Asked::Refused(why, _)) = self.asked().by_uuid.get(uuid) {
                return Some(format!(
                    "{STOCK_COPY}: adding the exclude to [{}] was refused ({why}); run `{INSTALL}`",
                    assigned.shard.index.name
                ));
            }
            if seen.closed || Instant::now() >= deadline {
                return Some(format!(
                    "{STOCK_COPY}: [{}] did not exclude this node within {} s; run `{INSTALL}`",
                    assigned.shard.index.name,
                    wait.as_secs()
                ));
            }
        }
    }

    fn asked(&self) -> std::sync::MutexGuard<'_, Asks> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// An engine that fails stock copies before they reach `inner`.
pub(crate) struct Guarded {
    /// The guard that decides.
    pub(crate) guard: Arc<Guard>,
    /// The engine of the copies of marked indices.
    pub(crate) inner: Arc<dyn Engine>,
}

impl Engine for Guarded {
    fn open(&self, state: &ClusterState, assigned: &Assigned) -> Result<(), String> {
        match self.guard.refusal(state, assigned, WAIT_EXCLUDED) {
            Some(why) => Err(why),
            None => self.inner.open(state, assigned),
        }
    }

    fn prepare(&self, state: &ClusterState, assigned: &Assigned) -> Prepared {
        // Only a copy of a marked index, or any on a member holding stock
        // shards, is readied: the open of any other asks the guard, which
        // may wait for the excludes.
        let marked = state
            .metadata
            .indices
            .get(&assigned.shard.index.name)
            .is_some_and(|index| is_marked(&index.settings));
        if marked || self.guard.placement.holds_stock() {
            self.inner.prepare(state, assigned)
        } else {
            Prepared::Ready
        }
    }

    fn promote(&self, state: &ClusterState, assigned: &Assigned) -> Result<(), String> {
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

    fn lost(&self) -> Vec<super::super::data_plane::Lost> {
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
        self.inner.verify_close(ask)
    }

    fn stats(
        &self,
        shard: &ShardId,
        flags: &CommonStatsFlags,
    ) -> Result<CommonStats, RemoteException> {
        self.inner.stats(shard, flags)
    }
}

/// Wraps `engine` so stock copies are failed as the returned [`Guard`]
/// decides; the caller starts the guard's thread once the data plane that
/// closes `committed` runs.
pub(crate) fn guard(
    placement: &Placement,
    engine: Arc<dyn Engine>,
    committed: &Arc<Committed>,
    reporter: Arc<dyn Reporter>,
) -> (Arc<dyn Engine>, Arc<Guard>) {
    let guard = Guard::new(placement.clone(), Arc::clone(committed), reporter);
    let engine = Arc::new(Guarded {
        guard: Arc::clone(&guard),
        inner: engine,
    });
    (engine, guard)
}

#[cfg(test)]
#[path = "guard_tests.rs"]
mod tests;
