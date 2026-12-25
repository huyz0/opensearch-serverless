//! The fallback route: the handler for every request no registered route
//! takes, where a node relays what it does not serve itself. A router has
//! none unless one is set, and then answers such a request 400 or 405.
//!
//! What it takes passes through as sent: any media type (YAML, CBOR and
//! SMILE included), and `filter_path` left to the node that answers. A path
//! under a deprecated prefix ([`Router::with_legacy_prefix`]) that no route
//! takes goes to the fallback, not to the successor's routes.

use super::{Handler, Route, Router};
use crate::method::Method;

impl Router {
    /// Sends every request that no route or prefix route takes, by path and
    /// method, to `handler`, with any query parameter, any media type and its
    /// answer unfiltered. Without it such a
    /// request is answered 400 (no route has the path) or 405 (routes have
    /// it with other methods only).
    pub fn with_fallback(mut self, handler: impl Handler + 'static) -> Self {
        self.fallback = Some(Route {
            method: Method::Get,
            pattern: super::FALLBACK_PATTERN,
            // ALLOC: startup only; a fallback has no segments.
            segments: Vec::new(),
            params: &[],
            defer_query_check: false,
            // ALLOC: startup only; one handler.
            handler: std::sync::Arc::new(handler),
            prefix: true,
            fallback: true,
            gate: self.gate.clone(),
            owner: self.owner,
        });
        self
    }
}

#[cfg(test)]
#[path = "router_fallback_tests.rs"]
mod tests;
