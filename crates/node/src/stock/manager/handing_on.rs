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
//! action it does not serve is not found, as at any other time; each one
//! is logged the first time it is seen, from a bounded table, so the
//! actions a Rust manager is still asked for show in the log.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::server::{Handler, Request, ServerConfig, Unknown};
use oss_transport::stream::Output;

/// `NodeClosedException`'s registry id.
const NODE_CLOSED: i32 = 9;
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
    /// A full leader leads: not found, and logged.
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
pub(crate) struct Answering(AtomicU8);

impl Answering {
    /// The mode now.
    pub(crate) fn get(&self) -> Unserved {
        Unserved::of(self.0.load(Ordering::Acquire))
    }

    /// Sets the mode.
    pub(crate) fn set(&self, mode: Unserved) {
        self.0.store(mode as u8, Ordering::Release);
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
/// the actions no handler serves by it.
pub(crate) fn handing_on(eligible: bool, server: &mut ServerConfig) -> Arc<Answering> {
    let mode = Arc::new(Answering::default());
    if eligible {
        server.unknown = Some(Unknown(Arc::new(HandingOn {
            mode: Arc::clone(&mode),
            seen: Mutex::new(HashSet::new()),
        })));
    }
    mode
}

/// The exception `action` gets in `mode`.
fn answer(action: &str, mode: Unserved) -> RemoteException {
    if mode != Unserved::HandingOn {
        return RemoteException::action_not_found(action);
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
