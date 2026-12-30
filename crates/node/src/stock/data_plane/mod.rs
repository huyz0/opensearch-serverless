//! The member's data plane: the `hybrid` and `ebs` shard copies the Java
//! manager assigns to this node (ADR 0218, as amended for hosting; spec
//! `docs/specs/stock-shard-lifecycle`).
//!
//! The manager decides placement. Each state the member applies while it
//! follows a manager is planned against the copies held ([`plan`]): a copy
//! assigned here is opened through the [`Engine`] and reported started, or
//! reported failed with the engine's reason; a copy no longer assigned
//! here is closed. One thread does it, so the engine sees one change at a
//! time. Reports are sent with each new state, as the Java sends them, and
//! a state whose reports could not be sent is planned again after
//! [`RETRY`].

mod bucket;
pub(crate) use bucket::Bucket;
pub(crate) use fence::Fence;
mod closed;
mod deleted;
mod delta_head;
mod ebs;
pub(crate) use closed::{Applied, Closing};
mod departed;
mod engine;
mod fence;
mod gate;
mod gateway;
pub(crate) use gateway::OnDisk;
mod log_upkeep;
mod opens;
mod own_quorum;
mod packs;
mod plan;
mod projection;
mod reclaim;
mod reclaim_engine;
mod reclaim_intent;
mod reclaim_when;
mod refresh;
pub(crate) use refresh::time_value;
mod report;
mod restore;
pub(crate) use delta_head::{DeltaHeads, MemberHeads};
pub(crate) use restore::{Restoring, Sources, StillThere};
mod search;
mod search_answer;
pub(crate) use search_answer::answer as search_answer;
mod search_sort;
mod settled;
mod signed;
pub(crate) use signed::Signed;
mod stats;
mod stop;
pub(crate) use settled::Settled;
mod writers;
mod zones;
pub(crate) use log_upkeep::start_upkeep;
use packs::collect_packs;
pub(crate) use reclaim_engine::reclaiming;
pub(crate) use writers::Writers;
pub(crate) use zones::zone_shortfall;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use oss_stock_cluster_state::ClusterState;
use oss_transport::node::DiscoveryNode;
use oss_transport::server::Handlers;

pub(crate) use deleted::deleted;
pub(crate) use engine::{Engine, Held, Later, Lost, Prepared, recovery_refused};
#[cfg(test)]
pub(crate) use engine::{NO_BUCKET, NoBucket};
pub(crate) use plan::{Assigned, Ledger};
pub(crate) use report::{OverTransport, Reporter};

use super::committed::Committed;
use super::placement::Placement;
use plan::{Failure, OPEN_FAILED, Step, UPDATE_FAILED};

/// How long a state is kept before its unsent reports are tried again.
const RETRY: Duration = Duration::from_secs(1);

/// Adds the gateway allocator's actions, answered for `local` serving the
/// modes `placement` names, from the state `committed` holds, what
/// `engine` writes and the stock copies on `disk`, and the actions the
/// data plane refuses by name unless a handler answers them already.
pub(crate) fn add_handlers(
    handlers: &mut Handlers,
    member: (&DiscoveryNode, &Placement),
    committed: &Arc<Committed>,
    (engine, disk): (&Arc<dyn Engine>, Option<&Arc<dyn OnDisk>>),
) {
    gateway::add(handlers, member, committed, (engine, disk));
    // A member holding stock primaries answers it from them already.
    if handlers.get(engine::START_RECOVERY).is_none() {
        handlers.insert(
            engine::START_RECOVERY.to_owned(),
            Arc::new(engine::RefuseRecovery),
        );
    }
}

/// The running data plane; dropping it stops its reports, closes the
/// slot's waiters out and waits for the thread, which closes every copy it
/// holds.
pub(crate) struct DataPlane {
    committed: Arc<Committed>,
    stopping: Arc<AtomicBool>,
    stop_by: Arc<OnceLock<Instant>>,
    thread: Option<JoinHandle<()>>,
}

impl DataPlane {
    /// Starts the thread for the node `local`, acting on the states
    /// `committed` holds.
    ///
    /// # Errors
    ///
    /// The thread not starting.
    pub(crate) fn start(
        local: String,
        committed: Arc<Committed>,
        (ledger, settled): (Arc<Mutex<Ledger>>, Arc<Settled>),
        (engine, reporter): (Arc<dyn Engine>, Arc<dyn Reporter>),
    ) -> std::io::Result<Self> {
        let slot = Arc::clone(&committed);
        let stopping = Arc::new(AtomicBool::new(false));
        let stop_by = Arc::new(OnceLock::new());
        let plane = Plane {
            local,
            ledger,
            settled,
            engine,
            reporter,
            stopping: Arc::clone(&stopping),
            stop_by: Arc::clone(&stop_by),
        };
        let thread = thread::Builder::new()
            .name("stock-data-plane".into())
            .spawn(move || plane.run(&slot))?;
        Ok(Self {
            committed,
            stopping,
            stop_by,
            thread: Some(thread),
        })
    }

    /// Starts no close at or past `deadline` once dropped; the first
    /// deadline set holds.
    pub(crate) fn stop_by(&self, deadline: Instant) {
        let _ = self.stop_by.set(deadline);
    }
}

impl Drop for DataPlane {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        self.committed.close();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The thread's parts.
pub(crate) struct Plane {
    pub(crate) local: String,
    pub(crate) ledger: Arc<Mutex<Ledger>>,
    /// Set to each state's version once its steps are done.
    pub(crate) settled: Arc<Settled>,
    pub(crate) engine: Arc<dyn Engine>,
    pub(crate) reporter: Arc<dyn Reporter>,
    /// Set when the member stops: no step starts and a report gives up.
    pub(crate) stopping: Arc<AtomicBool>,
    /// When a stop starts no more closes, if it is bounded.
    pub(crate) stop_by: Arc<OnceLock<Instant>>,
}

impl Plane {
    /// Plans each state applied while following its own manager; a state
    /// kept from an earlier manager waits for the new one's. A state whose
    /// reports were not all sent is planned again after [`RETRY`].
    pub(crate) fn run(&self, committed: &Committed) {
        let mut changes = u64::MAX;
        let mut owed = false;
        loop {
            let now = Instant::now();
            let seen = committed.wait_change(changes, now.checked_add(RETRY).unwrap_or(now));
            if seen.closed || self.stopped() {
                break;
            }
            self.engine.tidy();
            owed |= self.record_lost();
            let changed = seen.changes != changes;
            changes = seen.changes;
            if !changed && !owed {
                continue;
            }
            owed = match (&seen.state, &seen.leader) {
                (Some(state), Some(leader))
                    if state.nodes.cluster_manager.as_deref() == Some(leader.as_str()) =>
                {
                    let sent = self.apply(state);
                    self.mark_settled(state);
                    !sent
                }
                _ => false,
            };
        }
        self.close_all();
    }

    /// Records failed each copy the engine lost while open, which the next
    /// plan reports: whether there was any. A copy the ledger does not hold
    /// under that allocation id was closed or replaced meanwhile.
    pub(crate) fn record_lost(&self) -> bool {
        let mut any = false;
        for lost in self.engine.lost() {
            let held = self
                .ledger()
                .held()
                .find(|a| a.shard == lost.shard && a.copy.allocation_id == lost.allocation_id)
                .cloned();
            let Some(assigned) = held else {
                continue;
            };
            oss_obs::warn!(
                "stock shard copy failed while open",
                index = lost.shard.index.name.as_str(),
                shard = lost.shard.id,
                why = lost.reason.as_str()
            );
            self.ledger()
                .failed(assigned, Failure::while_open(lost.reason));
            any = true;
        }
        any
    }

    /// Records `state` settled once its steps are done; a stop cuts them
    /// short, and then it never settled.
    pub(crate) fn mark_settled(&self, state: &ClusterState) {
        if !self.stopped() {
            self.settled.set(state.version);
        }
    }

    /// Plans `state` and does each step: whether every report owed was
    /// sent.
    pub(crate) fn apply(&self, state: &ClusterState) -> bool {
        self.engine.forget_deleted(state);
        let steps = self.ledger().plan(state, &self.local);
        let mut sent = true;
        // ALLOC: the copies a state opens here, once a state.
        let mut ready = Vec::new();
        for step in steps {
            if self.stopped() {
                return false;
            }
            sent &= match step {
                Step::Close(shard) => {
                    self.ledger().closed(&shard);
                    self.engine.close(&shard);
                    oss_obs::info!(
                        "stock shard copy closed",
                        index = shard.index.name.as_str(),
                        shard = shard.id
                    );
                    true
                }
                Step::Drop(shard) => {
                    self.ledger().closed(&shard);
                    self.engine.drop_deleted(&shard);
                    oss_obs::info!(
                        "stock shard copy dropped, its index deleted",
                        index = shard.index.name.as_str(),
                        shard = shard.id
                    );
                    true
                }
                Step::Open(assigned) => match self.engine.prepare(state, &assigned) {
                    Prepared::Ready => {
                        // ALLOC: one copy a state opens here.
                        ready.push(assigned);
                        true
                    }
                    // Not held and not reported: planned again after RETRY.
                    Prepared::Pending => false,
                    Prepared::Failed(why) => self.settle(state, assigned, Err((OPEN_FAILED, why))),
                },
                Step::Promote(assigned) => {
                    let promoted = self.engine.promote(state, &assigned);
                    self.settle(state, assigned, promoted.map_err(|e| (UPDATE_FAILED, e)))
                }
                Step::Started(assigned) => self.report_started(state, &assigned),
                Step::Fail(assigned, failure) => self.fail(state, assigned, failure),
            };
        }
        sent & self.open_ready(state, ready)
    }

    /// Opens the copies `ready` at once and settles each in turn: whether
    /// every report owed was sent. A copy not tried because the member is
    /// stopping is planned again; one open when it stopped is held, so the
    /// stop closes it, and not reported.
    fn open_ready(&self, state: &ClusterState, ready: Vec<Assigned>) -> bool {
        if ready.is_empty() {
            return true;
        }
        let started = Instant::now();
        let stopping = || self.stopped();
        let (outcomes, at_once) = opens::open_all(self.engine.as_ref(), state, &ready, &stopping);
        oss_obs::info!(
            "stock shard copies opened",
            copies = ready.len(),
            at_once = at_once,
            ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
        );
        let mut sent = true;
        for (assigned, outcome) in ready.into_iter().zip(outcomes) {
            sent &= match outcome {
                opens::Opened::Open if self.stopped() => {
                    oss_obs::info!(
                        "stock shard copy opened at stop",
                        index = assigned.shard.index.name.as_str(),
                        shard = assigned.shard.id
                    );
                    // ALLOC: the copy, kept while held.
                    self.ledger().opened(assigned);
                    false
                }
                opens::Opened::Open => self.settle(state, assigned, Ok(())),
                opens::Opened::NotRun => false,
                opens::Opened::Refused(why) => {
                    self.settle(state, assigned, Err((OPEN_FAILED, why)))
                }
                opens::Opened::Panicked => {
                    oss_obs::error!(
                        "stock shard copy open panicked",
                        index = assigned.shard.index.name.as_str(),
                        shard = assigned.shard.id
                    );
                    // What the open took is let go of: the ledger never held it.
                    self.engine.close(&assigned.shard);
                    // ALLOC: the reason, an open that panicked.
                    let why = "the open panicked".to_owned();
                    self.settle(state, assigned, Err((OPEN_FAILED, why)))
                }
            };
        }
        sent
    }

    /// Records the outcome of opening or promoting `assigned` and reports
    /// it: whether the report owed was sent.
    fn settle(
        &self,
        state: &ClusterState,
        assigned: Assigned,
        outcome: Result<(), (&'static str, String)>,
    ) -> bool {
        match outcome {
            Ok(()) => {
                oss_obs::info!(
                    "stock shard copy ready",
                    index = assigned.shard.index.name.as_str(),
                    shard = assigned.shard.id,
                    primary = assigned.copy.primary,
                    allocation_id = assigned.copy.allocation_id.as_str()
                );
                // ALLOC: the copy, kept while held.
                self.ledger().opened(assigned.clone());
                !assigned.initializing || self.report_started(state, &assigned)
            }
            Err((message, reason)) => {
                self.fail(state, assigned, Failure::new(message, Some(reason)))
            }
        }
    }

    /// Drops `assigned` if held, records it failed and reports it.
    fn fail(&self, state: &ClusterState, assigned: Assigned, failure: Failure) -> bool {
        oss_obs::warn!(
            "stock shard copy failed",
            index = assigned.shard.index.name.as_str(),
            shard = assigned.shard.id,
            message = failure.message.as_ref(),
            why = failure.reason.as_deref().unwrap_or("")
        );
        let held = self.ledger().copy(&assigned.shard).is_some();
        // ALLOC: the copy and its failure, kept until the table drops it.
        self.ledger().failed(assigned.clone(), failure.clone());
        if held {
            self.engine.close(&assigned.shard);
        }
        let sent = self.send(state, report::FAILURE, report::failed(&assigned, &failure));
        if sent {
            self.ledger().reported_failed(
                &assigned.shard,
                &assigned.copy.allocation_id,
                state.version,
            );
        }
        sent
    }

    fn report_started(&self, state: &ClusterState, assigned: &Assigned) -> bool {
        let sent = self.send(state, report::STARTED, report::started(assigned));
        if sent {
            self.ledger().reported_started(
                &assigned.shard,
                &assigned.copy.allocation_id,
                state.version,
            );
        }
        sent
    }

    /// Sends `body` to `state`'s manager: whether it was sent.
    fn send(
        &self,
        state: &ClusterState,
        action: &'static str,
        body: Result<Vec<u8>, String>,
    ) -> bool {
        let Some(node) = state
            .nodes
            .cluster_manager
            .as_deref()
            .and_then(|id| state.nodes.nodes.get(id))
        else {
            return false;
        };
        let give_up = || self.stopped();
        let sent = body.and_then(|body| self.reporter.send(node, action, &body, &give_up));
        if let Err(why) = &sent {
            oss_obs::warn!(
                "stock shard report not sent",
                action = action,
                manager = node.name.as_str(),
                why = why.as_str()
            );
        }
        sent.is_ok()
    }

    /// Closes every copy held: the member stops.
    fn close_all(&self) {
        stop::close_all(
            &self.ledger,
            self.engine.as_ref(),
            self.stop_by.get().copied(),
        );
    }

    fn stopped(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    fn ledger(&self) -> std::sync::MutexGuard<'_, Ledger> {
        self.ledger.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
pub(crate) use support::{INDEX, routing, test_state, without_logs};

#[cfg(test)]
pub(crate) mod echo;
#[cfg(test)]
mod forward_tests;
#[cfg(test)]
#[path = "support.rs"]
mod support;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
#[cfg(test)]
mod vector_queries_tests;
