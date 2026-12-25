//! The member's data plane: the `hybrid` and `ebs` shard copies the Java
//! manager assigns to this node (ADR 0218, as amended for hosting; spec
//! `docs/specs/stock-shard-lifecycle`).
//!
//! The manager decides placement. Each state the member applies while it
//! follows a manager is planned against the copies held ([`plan`]): a copy
//! assigned here is opened through the [`Engine`] and reported started, or
//! reported failed with the engine's reason; a copy no longer assigned
//! here is closed. One thread does it, so the engine sees one change at a
//! time. A report that could not be sent is sent again on the next state,
//! or after [`RETRY`] with the same one.

mod engine;
mod plan;
mod report;

use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use oss_stock_cluster_state::ClusterState;
use oss_transport::server::Handlers;

pub(crate) use engine::{Engine, Held, NoBucket};
pub(crate) use plan::{Assigned, Ledger};
pub(crate) use report::{OverTransport, Reporter};

use super::committed::Committed;
use plan::Step;

/// How long a state is kept before its unsent reports are tried again.
const RETRY: Duration = Duration::from_secs(1);

/// Adds the actions the data plane refuses by name.
pub(crate) fn add_handlers(handlers: &mut Handlers) {
    handlers.insert(
        engine::START_RECOVERY.to_owned(),
        Arc::new(engine::RefuseRecovery),
    );
}

/// The running data plane; dropping it closes the slot's waiters out and
/// waits for the thread, which closes every copy it holds.
pub(crate) struct DataPlane {
    committed: Arc<Committed>,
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
        ledger: Arc<Mutex<Ledger>>,
        (engine, reporter): (Arc<dyn Engine>, Arc<dyn Reporter>),
    ) -> std::io::Result<Self> {
        let slot = Arc::clone(&committed);
        let thread = thread::Builder::new()
            .name("stock-data-plane".into())
            .spawn(move || {
                let plane = Plane {
                    local,
                    ledger,
                    engine,
                    reporter,
                };
                plane.run(&slot);
            })?;
        Ok(Self {
            committed,
            thread: Some(thread),
        })
    }
}

impl Drop for DataPlane {
    fn drop(&mut self) {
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
    pub(crate) engine: Arc<dyn Engine>,
    pub(crate) reporter: Arc<dyn Reporter>,
}

impl Plane {
    fn run(&self, committed: &Committed) {
        let mut changes = u64::MAX;
        loop {
            let now = Instant::now();
            let seen = committed.wait_change(changes, now.checked_add(RETRY).unwrap_or(now));
            if seen.closed {
                break;
            }
            changes = seen.changes;
            if let (Some(state), true) = (seen.state, seen.following) {
                self.apply(&state);
            }
        }
        self.close_all();
    }

    /// Plans `state` and does each step.
    pub(crate) fn apply(&self, state: &ClusterState) {
        let steps = self.ledger().plan(state, &self.local);
        for step in steps {
            match step {
                Step::Close(shard) => {
                    self.engine.close(&shard);
                    self.ledger().closed(&shard);
                    oss_obs::info!(
                        "stock shard copy closed",
                        index = shard.index.name.as_str(),
                        shard = shard.id
                    );
                }
                Step::Open(assigned) => {
                    let opened = self.engine.open(state, &assigned);
                    self.settle(state, assigned, opened);
                }
                Step::Promote(assigned) => {
                    let promoted = self.engine.promote(state, &assigned);
                    self.settle(state, assigned, promoted);
                }
                Step::Started(assigned) => self.report_started(state, &assigned),
                Step::Fail(assigned, reason) => self.report_failed(state, &assigned, &reason),
            }
        }
    }

    /// Records the outcome of opening or promoting `assigned` and reports it.
    fn settle(&self, state: &ClusterState, assigned: Assigned, outcome: Result<(), String>) {
        match outcome {
            Ok(()) => {
                oss_obs::info!(
                    "stock shard copy open",
                    index = assigned.shard.index.name.as_str(),
                    shard = assigned.shard.id,
                    primary = assigned.copy.primary,
                    allocation_id = assigned.copy.allocation_id.as_str()
                );
                self.ledger().opened(assigned.clone());
                if assigned.initializing {
                    self.report_started(state, &assigned);
                }
            }
            Err(reason) => {
                oss_obs::warn!(
                    "stock shard copy failed",
                    index = assigned.shard.index.name.as_str(),
                    shard = assigned.shard.id,
                    why = reason.as_str()
                );
                self.engine.close(&assigned.shard);
                self.ledger().failed(assigned.clone(), reason.clone());
                self.report_failed(state, &assigned, &reason);
            }
        }
    }

    fn report_started(&self, state: &ClusterState, assigned: &Assigned) {
        let Some((manager, sent)) = self.send(state, report::STARTED, report::started(assigned))
        else {
            return;
        };
        if sent {
            self.ledger()
                .reported_started(&assigned.shard, &assigned.copy.allocation_id, manager);
        }
    }

    fn report_failed(&self, state: &ClusterState, assigned: &Assigned, reason: &str) {
        let Some((manager, sent)) =
            self.send(state, report::FAILURE, report::failed(assigned, reason))
        else {
            return;
        };
        if sent {
            self.ledger()
                .reported_failed(&assigned.copy.allocation_id, manager);
        }
    }

    /// Sends `body` to `state`'s manager: its id and whether it was sent,
    /// or `None` with no manager known.
    fn send<'s>(
        &self,
        state: &'s ClusterState,
        action: &'static str,
        body: Result<Vec<u8>, String>,
    ) -> Option<(&'s str, bool)> {
        let id = state.nodes.cluster_manager.as_deref()?;
        let node = state.nodes.nodes.get(id)?;
        let sent = body.and_then(|body| self.reporter.send(node, action, &body));
        if let Err(why) = &sent {
            oss_obs::warn!(
                "stock shard report not sent",
                action = action,
                manager = node.name.as_str(),
                why = why.as_str()
            );
        }
        Some((id, sent.is_ok()))
    }

    /// Closes every copy held: the member stops.
    fn close_all(&self) {
        // ALLOC: the shards held, once at stop.
        let held: Vec<_> = self.ledger().held().map(|a| a.shard.clone()).collect();
        for shard in held {
            self.engine.close(&shard);
            self.ledger().closed(&shard);
        }
    }

    fn ledger(&self) -> std::sync::MutexGuard<'_, Ledger> {
        self.ledger.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
pub(crate) use tests::test_state;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
