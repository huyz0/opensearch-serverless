//! The request's trace context and root span at the edge
//! (docs/specs/request-tracing).

use crate::head::Head;
use oss_obs::context::{Scope, scope_from_headers, write_traceparent};
use oss_obs::span::{self, Guard, Kind};
use oss_obs::trace::TRACEPARENT_BYTES;

/// A request's context and root span; drop it when the request ends. The
/// span records first, while the context is still set.
pub(crate) struct Edge {
    _span: Guard,
    _context: Scope,
}

/// Makes the request's context the thread's, opens its root span and returns
/// the `traceparent` to answer with, ASCII.
///
/// ALLOC: none after a thread's first request while tracing is off; the
/// context reuses its buffers.
pub(crate) fn enter(head: &Head, buf: &[u8]) -> (Edge, [u8; TRACEPARENT_BYTES]) {
    let context = scope_from_headers(
        head.header(buf, "traceparent"),
        head.header(buf, "x-opaque-id"),
        None,
    );
    let method = buf
        .get(head.method.clone())
        .and_then(|m| std::str::from_utf8(m).ok())
        .unwrap_or_default();
    let mut out = [0u8; TRACEPARENT_BYTES];
    let _ = write_traceparent(&mut out);
    let edge = Edge {
        _span: span::root("rest.request", method, Kind::Server),
        _context: context,
    };
    (edge, out)
}
