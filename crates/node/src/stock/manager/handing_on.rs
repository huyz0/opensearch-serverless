//! What an eligible member answers a request it has no handler for.
//!
//! While a caretaker leads, and until this node follows the manager it
//! handed the role to, it answers the exception after which the Java
//! sender waits for the next cluster state and sends the request again,
//! to the new manager. A cluster-manager action forwarded from another
//! node (`TransportClusterManagerNodeAction`) is sent again on a lost
//! connection or a `NodeClosedException` only; any other action answers
//! `NodeClosedException` too, plugin actions included, since no list of
//! them is complete: one that is not a cluster-manager action retries
//! until its own timeout, as it would on a closing Java node. Shard
//! reports have handlers of their own on an eligible member.
//!
//! While a full leader leads (ADR 0227) no hand-over is pending, so an
//! action it does not serve is refused by name, an `OpenSearchException`
//! telling the operator to give a Java node the role, rather than Java's
//! bare "no handler for action"; each one is logged the first time it is
//! seen, from a bounded table, so the actions a Rust manager is still
//! asked for show in the log. At other times an unserved action is not
//! found. A leading member serves the term check
//! ([`super::serve_term`]).

use std::collections::HashSet;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::server::{Handler, Handlers, Request, ServerConfig, Unknown};
use oss_transport::stream::Output;

use oss_stock_wire::cluster_health::actions::HEALTH;
use oss_stock_wire::cluster_state::ACTION as STATE;
use oss_stock_wire::index_settings::actions::GET as GET_SETTINGS;

use super::super::committed::Committed;
use super::health_waits::{Waits, Wake};
use super::serve_health::{HealthCheck, Load};
use super::serve_settings::GetSettings;
use super::serve_state::StateRead;
use super::serve_term::{Newest, TERM, TermCheck};

/// `NodeClosedException`'s registry id.
const NODE_CLOSED: i32 = 9;
/// `OpenSearchException`'s registry id.
const OPENSEARCH: i32 = 68;
/// The most distinct unserved actions remembered; past it the table
/// starts again and each is logged once more.
const MAX_SEEN: usize = 256;

/// How an action no handler serves is answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Unserved {
    /// Not found: this node neither leads nor hands the role on.
    NotFound = 0,
    /// A caretaker leads, or this node hands the role on: the sender is
    /// told to retry.
    HandingOn = 1,
    /// A full leader leads: refused by name, and logged.
    Leading = 2,
}

impl Unserved {
    fn of(raw: u8) -> Self {
        match raw {
            1 => Self::HandingOn,
            2 => Self::Leading,
            _ => Self::NotFound,
        }
    }
}

/// The driver's answer mode for unserved actions, shared with the
/// server's handler.
#[derive(Debug, Default)]
pub(crate) struct Answering {
    mode: AtomicU8,
    /// What the term check answers while this node leads.
    pub(crate) newest: Newest,
    /// What a health answer reports of the leader's queue and fetches.
    pub(crate) load: Load,
    /// Rung when the leader applies a state or empties its queue.
    pub(crate) wake: Wake,
}

impl Answering {
    /// The mode now.
    pub(crate) fn get(&self) -> Unserved {
        Unserved::of(self.mode.load(Ordering::Acquire))
    }

    /// Sets the mode.
    pub(crate) fn set(&self, mode: Unserved) {
        self.mode.store(mode as u8, Ordering::Release);
    }

    /// Notes the leader's load (from [`super::Stand::load`]); rings
    /// [`Answering::wake`] when its queue empties.
    pub(crate) fn set_load(&self, load: (usize, u64, usize)) {
        let was = self.load.pending();
        self.load.set(load);
        if was != 0 && load.0 == 0 {
            self.wake.poke();
        }
    }
}

/// Answers the actions no other handler serves.
struct HandingOn {
    mode: Arc<Answering>,
    seen: Mutex<HashSet<String>>,
}

impl HandingOn {
    /// Whether `action` was not seen before, now noted.
    fn first_sight(&self, action: &str) -> bool {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        if seen.contains(action) {
            return false;
        }
        if seen.len() >= MAX_SEEN {
            seen.clear();
        }
        // ALLOC: one action name per distinct unserved action, at most MAX_SEEN.
        seen.insert(action.to_owned())
    }
}

impl Handler for HandingOn {
    fn handle(&self, request: &Request<'_>, _: &mut Output<'_>) -> Result<(), RemoteException> {
        let mode = self.mode.get();
        match mode {
            Unserved::HandingOn => oss_obs::info!(
                "stock cluster-manager handing on: a request sent to retry",
                action = request.action
            ),
            Unserved::Leading if self.first_sight(request.action) => oss_obs::warn!(
                "stock cluster-manager does not serve an action",
                action = request.action
            ),
            Unserved::Leading | Unserved::NotFound => {}
        }
        Err(answer(request.action, mode))
    }
}

/// The mode the driver sets; on an `eligible` member, `server` answers
/// the actions no handler serves by it, and `handlers` gain the term
/// check, answered from the mode's newest committed state, and cluster
/// health and index settings, answered from `committed`, while this node
/// leads.
pub(crate) fn handing_on(
    eligible: bool,
    (server, handlers): (&mut ServerConfig, &mut Handlers),
    committed: &Arc<Committed>,
) -> Arc<Answering> {
    let mode = Arc::new(Answering::default());
    if eligible {
        server.unknown = Some(Unknown(Arc::new(HandingOn {
            mode: Arc::clone(&mode),
            seen: Mutex::new(HashSet::new()),
        })));
        let check = TermCheck {
            mode: Arc::clone(&mode),
        };
        // ALLOC: one handler entry per node.
        handlers.insert(TERM.to_owned(), Arc::new(check));
        let health = HealthCheck {
            mode: Arc::clone(&mode),
            committed: Arc::clone(committed),
            waits: Waits::new(Arc::clone(&mode), Arc::clone(committed)),
        };
        // ALLOC: one handler entry per node.
        handlers.insert(HEALTH.to_owned(), Arc::new(health));
        let settings = GetSettings {
            mode: Arc::clone(&mode),
            committed: Arc::clone(committed),
        };
        // ALLOC: one handler entry per node.
        handlers.insert(GET_SETTINGS.to_owned(), Arc::new(settings));
        let state = StateRead {
            mode: Arc::clone(&mode),
            committed: Arc::clone(committed),
            customs: oss_stock_cluster_state::customs::registry(),
        };
        // ALLOC: one handler entry per node.
        handlers.insert(STATE.to_owned(), Arc::new(state));
    }
    mode
}

/// The exception `action` gets in `mode`.
fn answer(action: &str, mode: Unserved) -> RemoteException {
    match mode {
        Unserved::NotFound => return RemoteException::action_not_found(action),
        Unserved::Leading => {
            return RemoteException {
                kind: Some(ExceptionKind::OpenSearch(OPENSEARCH)),
                // ALLOC: one message per refused request.
                message: Some(format!(
                    "the Rust cluster manager does not serve [{action}] yet; give a Java node the cluster_manager role"
                )),
                complete: true,
                ..RemoteException::default()
            };
        }
        Unserved::HandingOn => {}
    }
    RemoteException {
        kind: Some(ExceptionKind::OpenSearch(NODE_CLOSED)),
        // ALLOC: one message per refused request.
        message: Some("node closed: this node is handing the cluster-manager role on".to_owned()),
        complete: true,
        ..RemoteException::default()
    }
}

#[cfg(test)]
#[path = "handing_on_tests.rs"]
mod tests;
