//! The request's trace context at the edge (docs/specs/request-tracing).

use oss_obs::context::{Scope, scope_from_headers, write_traceparent};
use oss_obs::trace::TRACEPARENT_BYTES;

/// Makes the request's context the thread's until the guard drops, and
/// returns the `traceparent` to answer with, ASCII.
///
/// ALLOC: none after a thread's first request; the context reuses its buffers.
pub(crate) fn enter(
    traceparent: Option<&str>,
    opaque_id: Option<&str>,
) -> (Scope, [u8; TRACEPARENT_BYTES]) {
    let guard = scope_from_headers(traceparent, opaque_id, None);
    let mut out = [0u8; TRACEPARENT_BYTES];
    let _ = write_traceparent(&mut out);
    (guard, out)
}
