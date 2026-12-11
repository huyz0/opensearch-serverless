//! The request context: set once at the edge, read by every log line and
//! record, carried over the transport as headers.
//!
//! The thread holds one context and reuses its buffers, so a request that
//! starts, runs and ends on a thread allocates nothing for it after the
//! thread's first request.

use crate::trace::{SpanId, TRACEPARENT_BYTES, TraceId, Traceparent};
use std::cell::RefCell;

/// The header carrying the W3C trace context between nodes and from clients.
pub const TRACEPARENT_HEADER: &str = "traceparent";
/// The header carrying the client's opaque id.
pub const OPAQUE_ID_HEADER: &str = "x-opaque-id";
/// The header carrying the tenant between nodes.
pub const TENANT_HEADER: &str = "x-oss-tenant";

/// The longest opaque id or tenant kept; longer values are cut.
pub const MAX_FIELD_BYTES: usize = 256;

/// What identifies one request across logs, records and nodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestContext {
    /// The trace the request belongs to: the caller's, or minted here.
    pub trace_id: TraceId,
    /// The span that called this node; fresh when the request started here.
    pub parent_span: SpanId,
    /// This node's span for the request: the parent of what it sends onward.
    pub span_id: SpanId,
    /// Whether the caller, or this node's head sampling, chose to trace it.
    pub sampled: bool,
    /// The client's `X-Opaque-Id`, cut to [`MAX_FIELD_BYTES`]; empty when none.
    pub opaque_id: String,
    /// The tenant, cut to [`MAX_FIELD_BYTES`]; empty when none.
    pub tenant: String,
}

impl Default for RequestContext {
    fn default() -> Self {
        Self {
            trace_id: TraceId([0; 16]),
            parent_span: SpanId([0; 8]),
            span_id: SpanId([0; 8]),
            sampled: false,
            opaque_id: String::new(),
            tenant: String::new(),
        }
    }
}

fn set_bounded(into: &mut String, value: Option<&str>) {
    into.clear();
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return;
    };
    let mut end = value.len().min(MAX_FIELD_BYTES);
    while !value.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    into.push_str(value.get(..end).unwrap_or_default());
}

impl RequestContext {
    /// The context for a request carrying these headers. A valid
    /// `traceparent` is adopted; any other value, or none, mints a fresh
    /// trace id and leaves the request unsampled.
    pub fn from_headers(
        traceparent: Option<&str>,
        opaque_id: Option<&str>,
        tenant: Option<&str>,
    ) -> Self {
        let mut ctx = Self::default();
        ctx.fill(traceparent, opaque_id, tenant);
        ctx
    }

    /// Overwrites this context from headers, keeping its buffers.
    pub fn fill(
        &mut self,
        traceparent: Option<&str>,
        opaque_id: Option<&str>,
        tenant: Option<&str>,
    ) {
        match traceparent.and_then(Traceparent::parse) {
            Some(t) => {
                self.trace_id = t.trace_id;
                self.parent_span = t.parent_id;
                self.sampled = t.sampled;
            }
            None => {
                self.trace_id = TraceId::generate();
                self.parent_span = SpanId::generate();
                self.sampled = crate::config::sample_new_request();
            }
        }
        self.span_id = SpanId::generate();
        set_bounded(&mut self.opaque_id, opaque_id);
        set_bounded(&mut self.tenant, tenant);
    }

    /// The headers a call to another node carries for this request: its
    /// trace with this node's span as the parent, the opaque id and the
    /// tenant when set.
    pub fn outgoing_headers(&self) -> Vec<(String, String)> {
        // ALLOC: up to three headers on a call that already allocates its own.
        let mut headers = Vec::with_capacity(3);
        headers.push((
            TRACEPARENT_HEADER.to_owned(),
            self.traceparent(self.span_id).to_string(),
        ));
        if !self.opaque_id.is_empty() {
            headers.push((OPAQUE_ID_HEADER.to_owned(), self.opaque_id.clone()));
        }
        if !self.tenant.is_empty() {
            headers.push((TENANT_HEADER.to_owned(), self.tenant.clone()));
        }
        headers
    }

    /// The `traceparent` to send onward: this trace, `span` as the parent.
    pub fn traceparent(&self, span: SpanId) -> Traceparent {
        Traceparent {
            trace_id: self.trace_id,
            parent_id: span,
            sampled: self.sampled,
        }
    }
}

#[derive(Default)]
struct Slot {
    current: Option<RequestContext>,
    /// A finished context kept for its buffers.
    spare: Option<RequestContext>,
}

thread_local! {
    static SLOT: RefCell<Slot> = RefCell::new(Slot::default());
}

/// Runs `f` with the context of the request this thread is serving, if any.
/// The accessor for log lines and records: no allocation, no clone.
pub fn with_current<R>(f: impl FnOnce(Option<&RequestContext>) -> R) -> R {
    SLOT.with(|s| f(s.borrow().current.as_ref()))
}

/// The headers to send with a call from this thread: none without a
/// request context, so a call outside a request is unchanged.
pub fn outgoing_headers() -> Vec<(String, String)> {
    with_current(|c| c.map(RequestContext::outgoing_headers).unwrap_or_default())
}

/// Makes the context a call's headers describe the thread's, until the
/// guard drops: the receiving side of [`outgoing_headers`].
pub fn scope_from_pairs(headers: &[(String, String)]) -> Scope {
    let get = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    scope_from_headers(
        get(TRACEPARENT_HEADER),
        get(OPAQUE_ID_HEADER),
        get(TENANT_HEADER),
    )
}

/// An owned copy of the thread's context, to hand to another thread (see
/// [`scope`]). Allocates; call it at a hand-off, not per log line.
pub fn capture() -> Option<RequestContext> {
    with_current(|c| c.cloned())
}

/// Sets the tenant of the request this thread is serving, where the node
/// learns it (the headers carry none for a search of a tenant's index); the
/// logs, spans and calls to other nodes of the rest of the request carry it.
/// Nothing without a request.
pub fn set_tenant(tenant: &str) {
    SLOT.with(|s| {
        if let Some(c) = s.borrow_mut().current.as_mut() {
            set_bounded(&mut c.tenant, Some(tenant));
        }
    });
}

/// The thread's trace id, if a request is being served.
pub fn trace_id() -> Option<TraceId> {
    with_current(|c| c.map(|c| c.trace_id))
}

/// Writes the onward `traceparent` for the thread's context into `buf`: its
/// trace, its own span as parent. `None` without a context.
pub fn write_traceparent(buf: &mut [u8; TRACEPARENT_BYTES]) -> Option<&str> {
    with_current(|c| c.map(|c| c.traceparent(c.parent_span).write_into(buf)))?;
    std::str::from_utf8(buf).ok()
}

/// Makes a context from these headers the thread's until the guard drops.
pub fn scope_from_headers(
    traceparent: Option<&str>,
    opaque_id: Option<&str>,
    tenant: Option<&str>,
) -> Scope {
    SLOT.with(|s| {
        let mut slot = s.borrow_mut();
        let mut ctx = slot.spare.take().unwrap_or_default();
        ctx.fill(traceparent, opaque_id, tenant);
        let previous = slot.current.replace(ctx);
        Scope { previous }
    })
}

/// Makes `ctx` the thread's context until the guard drops, then restores the
/// one before it, also when the thread unwinds.
pub fn scope(ctx: RequestContext) -> Scope {
    let previous = SLOT.with(|s| s.borrow_mut().current.replace(ctx));
    Scope { previous }
}

/// Restores the previous thread context on drop; see [`scope`].
#[must_use = "the context is restored when the guard drops"]
pub struct Scope {
    previous: Option<RequestContext>,
}

impl Drop for Scope {
    fn drop(&mut self) {
        let previous = self.previous.take();
        // `try_with`: a guard dropped during thread teardown has nothing to restore.
        let _ = SLOT.try_with(|s| {
            let mut slot = s.borrow_mut();
            let ended = std::mem::replace(&mut slot.current, previous);
            slot.spare = ended;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TP: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

    fn opaque() -> Option<String> {
        with_current(|c| c.map(|c| c.opaque_id.clone()))
    }

    #[test]
    fn a_valid_traceparent_is_adopted() {
        let ctx = RequestContext::from_headers(Some(TP), Some("op-1"), Some("acme"));
        assert_eq!(ctx.trace_id.to_string(), "4bf92f3577b34da6a3ce929d0e0e4736");
        assert_eq!(ctx.parent_span.to_string(), "00f067aa0ba902b7");
        assert!(ctx.sampled);
        assert_eq!(
            (ctx.opaque_id.as_str(), ctx.tenant.as_str()),
            ("op-1", "acme")
        );
    }

    #[test]
    fn a_missing_or_bad_traceparent_mints_a_fresh_trace() {
        let a = RequestContext::from_headers(None, None, None);
        let b = RequestContext::from_headers(Some("nonsense"), None, None);
        assert_ne!(a.trace_id, b.trace_id);
        assert_eq!(a.opaque_id, "");
    }

    #[test]
    fn long_and_blank_fields_are_bounded() {
        let long = "é".repeat(400);
        let ctx = RequestContext::from_headers(None, Some(&long), Some("   "));
        assert!(ctx.opaque_id.len() <= MAX_FIELD_BYTES);
        assert!(ctx.opaque_id.chars().all(|c| c == 'é'));
        assert_eq!(ctx.tenant, "");
    }

    #[test]
    fn the_onward_traceparent_names_the_given_span() {
        let ctx = RequestContext::from_headers(Some(TP), None, None);
        assert_eq!(
            ctx.traceparent(SpanId([1; 8])).to_string(),
            "00-4bf92f3577b34da6a3ce929d0e0e4736-0101010101010101-01"
        );
    }

    #[test]
    fn a_scope_sets_nests_and_restores() {
        assert_eq!(opaque(), None);
        {
            let _o = scope_from_headers(None, Some("outer"), None);
            assert_eq!(opaque().as_deref(), Some("outer"));
            {
                let _i = scope_from_headers(None, Some("inner"), None);
                assert_eq!(opaque().as_deref(), Some("inner"));
            }
            assert_eq!(opaque().as_deref(), Some("outer"));
        }
        assert_eq!(opaque(), None);
    }

    #[test]
    fn a_scope_restores_when_the_thread_unwinds() {
        let handle = std::thread::spawn(|| {
            let result = std::panic::catch_unwind(|| {
                let _s = scope_from_headers(None, Some("x"), None);
                panic!("boom");
            });
            assert!(result.is_err());
            opaque().is_none()
        });
        assert!(handle.join().expect("joins"));
    }

    #[test]
    fn contexts_are_per_thread_and_can_be_handed_over() {
        let _s = scope_from_headers(None, Some("here"), None);
        assert!(
            std::thread::spawn(|| opaque().is_none())
                .join()
                .expect("joins")
        );
        let moved = capture().expect("captured");
        let there = std::thread::spawn(move || {
            let _s = scope(moved);
            opaque()
        });
        assert_eq!(there.join().expect("joins").as_deref(), Some("here"));
    }

    #[test]
    fn a_finished_requests_buffers_are_reused_and_not_leaked_into_the_next() {
        drop(scope_from_headers(None, Some("first-request"), Some("t1")));
        let _s = scope_from_headers(None, None, None);
        with_current(|c| {
            let c = c.expect("set");
            assert_eq!((c.opaque_id.as_str(), c.tenant.as_str()), ("", ""));
        });
    }

    #[test]
    fn a_call_outside_a_request_carries_no_headers() {
        assert!(outgoing_headers().is_empty());
    }

    #[test]
    fn outgoing_headers_describe_the_request_and_rebuild_it_on_the_other_side() {
        let sent = {
            let _s = scope_from_headers(Some(TP), Some("op-5"), Some("acme"));
            outgoing_headers()
        };
        let names: Vec<&str> = sent.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names, ["traceparent", "x-opaque-id", "x-oss-tenant"]);
        let _there = scope_from_pairs(&sent);
        with_current(|c| {
            let c = c.expect("set");
            assert_eq!(c.trace_id.to_string(), &TP[3..35]);
            assert!(c.sampled);
            assert_eq!((c.opaque_id.as_str(), c.tenant.as_str()), ("op-5", "acme"));
            assert_ne!(
                c.parent_span.to_string(),
                "00f067aa0ba902b7",
                "the caller's span is the parent"
            );
        });
    }

    #[test]
    fn a_frame_without_the_headers_gets_a_fresh_trace() {
        let _s = scope_from_pairs(&[("unrelated".to_owned(), "x".to_owned())]);
        with_current(|c| {
            let c = c.expect("set");
            assert_eq!(c.opaque_id, "");
        });
    }

    #[test]
    fn a_tenant_set_mid_request_is_carried_and_none_is_set_outside_one() {
        set_tenant("ignored");
        assert!(capture().is_none());
        let _scope = scope_from_headers(Some(TP), None, None);
        assert_eq!(
            with_current(|c| c.map(|c| c.tenant.clone())),
            Some(String::new())
        );
        set_tenant("acme");
        assert_eq!(
            with_current(|c| c.map(|c| c.tenant.clone())).as_deref(),
            Some("acme")
        );
        assert!(
            outgoing_headers()
                .iter()
                .any(|(k, v)| k == TENANT_HEADER && v == "acme")
        );
    }

    #[test]
    fn the_traceparent_written_names_the_threads_trace() {
        let mut buf = [0u8; TRACEPARENT_BYTES];
        assert_eq!(write_traceparent(&mut buf), None);
        let _s = scope_from_headers(Some(TP), None, None);
        let text = write_traceparent(&mut buf).expect("written").to_owned();
        assert_eq!(text, TP);
        assert_eq!(trace_id().expect("set").to_string(), &TP[3..35]);
    }
}
