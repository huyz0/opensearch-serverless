//! The stock member's HTTP front (spec `docs/specs/stock-rest`).
//!
//! It answers a few requests itself, from this node's applied state, and
//! forwards every other request to a Java node, so a client sees the
//! cluster's own answers through it.

pub(crate) mod health;
mod java_order;
mod json;
mod listen;
mod params;
mod resolve;
mod state;
mod view;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use oss_rest::{Method, Request, Response, RestError, RouteError, Router};

use super::committed::Committed;

pub(crate) use listen::serve;

/// The `Content-Type` of a JSON answer, as Java sends it.
const JSON: &str = "application/json; charset=UTF-8";

/// `after` from now; a wait too long for the clock ends in about a century.
pub(crate) fn deadline(after: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(after)
        .or_else(|| now.checked_add(Duration::from_secs(100 * 365 * 86_400)))
        .unwrap_or(now)
}

/// Where a request this node does not answer goes.
pub(crate) trait Forward: Send + Sync {
    /// Sends `req` to a Java node and relays its answer to `resp`.
    ///
    /// # Errors
    ///
    /// No Java node reachable, named.
    fn forward(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError>;
}

/// What the routes read.
pub(crate) struct Front {
    pub(crate) committed: Arc<Committed>,
    pub(crate) forward: Arc<dyn Forward>,
    pub(crate) waiters: Waiters,
}

/// The local reads that may wait at once. A wait holds an HTTP worker for
/// its timeout, so they are bounded below the worker count: past the bound
/// a waiting read is refused with 429 rather than starving every request.
pub(crate) struct Waiters {
    held: AtomicUsize,
    max: usize,
}

/// One held wait, given back on drop.
pub(crate) struct Permit<'a>(&'a Waiters);

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.0.held.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Waiters {
    /// At most `max` waits at once.
    pub(crate) fn new(max: usize) -> Self {
        Self {
            held: AtomicUsize::new(0),
            max,
        }
    }

    /// A wait slot, or a 429 when all are held.
    ///
    /// # Errors
    ///
    /// Every slot held.
    pub(crate) fn hold(&self) -> Result<Permit<'_>, RestError> {
        let taken = self
            .held
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < self.max).then(|| n.saturating_add(1))
            });
        match taken {
            Ok(_) => Ok(Permit(self)),
            Err(_) => Err(RestError::exception(
                429,
                oss_rest::Exception::new(
                    "rejected_execution_exception",
                    format!(
                        "this node already holds {} waiting local reads; retry, or wait with a shorter timeout",
                        self.max
                    ),
                ),
            )),
        }
    }
}

impl Front {
    fn health(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        if !params::local(req)? {
            return self.forward.forward(req, resp);
        }
        let ask = health::Ask::read(req)?;
        let (status, body) = health::answer(&ask, &self.committed, &self.waiters)?;
        resp.send(status, JSON, &body)
    }

    fn state(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        if !params::local(req)? {
            return self.forward.forward(req, resp);
        }
        let ask = state::Ask::read(req)?;
        let body = state::answer(&ask, &self.committed, &self.waiters)?;
        resp.send(200, JSON, &body)
    }
}

/// The member's routes. Each native route takes its parameters only once
/// it knows it answers; a forwarded request is checked by the Java node.
///
/// # Errors
///
/// A route registered twice.
pub(crate) fn router(front: &Arc<Front>) -> Result<Router, RouteError> {
    let mut router = Router::new();
    for path in ["/_cluster/health", "/_cluster/health/{index}"] {
        let front = Arc::clone(front);
        router = router.route_with_deferred_query_params(
            Method::Get,
            path,
            health::PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| front.health(req, resp),
        )?;
    }
    for path in [
        "/_cluster/state",
        "/_cluster/state/{metric}",
        "/_cluster/state/{metric}/{indices}",
    ] {
        let front = Arc::clone(front);
        router = router.route_with_deferred_query_params(
            Method::Get,
            path,
            state::PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| front.state(req, resp),
        )?;
    }
    Ok(router)
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
