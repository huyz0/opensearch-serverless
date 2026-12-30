//! The fallback route: the handler for every request no registered route
//! takes, where a node relays what it does not serve itself. A router has
//! none unless one is set, and then answers such a request 400 or 405.
//!
//! What it takes passes through as sent: any media type (YAML, CBOR and
//! SMILE included), and `filter_path` left to the node that answers. A path
//! under a deprecated prefix ([`Router::with_legacy_prefix`]) that no route
//! takes goes to the fallback, not to the successor's routes.
//!
//! The divert is the same pass-through for requests a [`Divert`] claims by
//! method, path and headers alone, whatever route would take them: they go
//! to its handler before the guard, the authorizer, the request gate and
//! the cost scope, since the node they are relayed to judges them.

use std::sync::Arc;

use super::{Handler, Route, Router};
use crate::RestError;
use crate::head::Head;
use crate::method::Method;

/// The pattern the fallback and divert routes report, for logs and the
/// authorizer.
pub const FALLBACK_PATTERN: &str = "/*";

/// The routes for what no route takes, and for what a divert claims.
#[derive(Default)]
pub(crate) struct Fallbacks {
    /// The route for what no other route takes.
    pub(crate) last: Option<Route>,
    /// What claims a request ahead of every route, and the route it takes,
    /// asked in the order they were added: the first to claim takes it.
    diverts: Vec<(Arc<dyn Divert>, Route)>,
}

/// What a divert sees of a request: its line and headers, nothing of its
/// body.
pub struct Diverting<'a> {
    method: Method,
    path: &'a str,
    query: &'a str,
    head: &'a Head,
    buf: &'a [u8],
}

impl<'a> Diverting<'a> {
    /// The method.
    pub fn method(&self) -> Method {
        self.method
    }

    /// The path as sent, not percent-decoded.
    pub fn path(&self) -> &'a str {
        self.path
    }

    /// The query string as sent, without the `?`.
    pub fn query(&self) -> &'a str {
        self.query
    }

    /// The first value of the header `name` (any letter case).
    pub fn header(&self, name: &str) -> Option<&'a str> {
        self.head.header(self.buf, name)
    }
}

/// Decides, before a request is routed, whether it goes elsewhere.
pub trait Divert: Send + Sync {
    /// Whether `req` goes to the divert's handler. Called for every request
    /// with a known method, so it must be cheap once warm.
    ///
    /// # Errors
    ///
    /// The request cannot be placed now: the error is answered in its
    /// place, before the guard, so it must never judge credentials (a load
    /// refusal, a dependency that cannot be read).
    fn diverts(&self, req: &Diverting<'_>) -> Result<bool, RestError>;
}

/// A route that passes its request through, as sent.
fn pass_through(router: &Router, handler: Arc<dyn Handler>) -> Route {
    Route {
        method: Method::Get,
        pattern: FALLBACK_PATTERN,
        // ALLOC: startup only; a pass-through route has no segments.
        segments: Vec::new(),
        params: &[],
        defer_query_check: false,
        handler,
        prefix: true,
        fallback: true,
        gate: router.gate.clone(),
        owner: router.owner,
    }
}

impl Router {
    /// Sends every request that no route or prefix route takes, by path and
    /// method, to `handler`, with any query parameter, any media type and its
    /// answer unfiltered. Without it such a
    /// request is answered 400 (no route has the path) or 405 (routes have
    /// it with other methods only).
    pub fn with_fallback(mut self, handler: impl Handler + 'static) -> Self {
        // ALLOC: startup only; one handler.
        self.fallback.last = Some(pass_through(&self, Arc::new(handler)));
        self
    }

    /// Sends every request `divert` claims to `handler`, ahead of every
    /// route, the guard, the authorizer, the request gate and the cost
    /// scope, as the fallback passes it: any media type, its parameters and
    /// `filter_path` left to the handler, its body unread. Diverts are asked
    /// in the order they were added; the first to claim a request takes it,
    /// and the first to refuse it answers.
    pub fn with_divert(mut self, divert: Arc<dyn Divert>, handler: impl Handler + 'static) -> Self {
        // ALLOC: startup only; one handler.
        let route = pass_through(&self, Arc::new(handler));
        self.fallback.diverts.push((divert, route));
        self
    }

    /// The route of the first divert that claims the request.
    ///
    /// # Errors
    ///
    /// The divert's own, answered in the request's place.
    pub(crate) fn diverted(
        &self,
        method: Option<Method>,
        (path, query): (&str, &str),
        head: &Head,
        buf: &[u8],
    ) -> Result<Option<&Route>, RestError> {
        let Some(method) = method else {
            return Ok(None);
        };
        let seen = Diverting {
            method,
            path,
            query,
            head,
            buf,
        };
        for (divert, route) in &self.fallback.diverts {
            if route.live() && divert.diverts(&seen)? {
                return Ok(Some(route));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
#[path = "router_fallback_tests.rs"]
mod tests;
