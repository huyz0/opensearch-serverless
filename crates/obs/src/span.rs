//! Spans: one per request on a node, and one per call to another node.
//!
//! A span is recorded only while tracing is enabled and then only for a
//! sampled request, or, for a request's root span, when it was slow. The
//! spans go to this node's [`ring`](crate::ring) and, in a later slice, to
//! the exporter.

use crate::context;
use crate::trace::{SpanId, TraceId};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// What a span measures.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// This node serving a request: the HTTP edge or a transport handler.
    Server,
    /// This node waiting on a call to another node.
    Client,
    /// Work inside a request.
    Internal,
}

impl Kind {
    /// The name in `GET /_trace` and OTLP: `server`, `client` or `internal`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::Client => "client",
            Self::Internal => "internal",
        }
    }
}

/// A finished span.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Span {
    /// The trace it belongs to.
    pub trace_id: TraceId,
    /// Its own id.
    pub span_id: SpanId,
    /// Its parent, when it has one.
    pub parent_id: Option<SpanId>,
    /// What it measures, a fixed name.
    pub name: &'static str,
    /// The action, peer or route it names, cut to [`MAX_DETAIL_BYTES`].
    pub detail: String,
    /// What it is.
    pub kind: Kind,
    /// The node that recorded it.
    pub node: String,
    /// Start, nanoseconds since the Unix epoch.
    pub start_unix_nanos: u64,
    /// How long it ran.
    pub duration_nanos: u64,
    /// Numeric attributes: a breakdown such as `store_read_ms`.
    pub attrs: Vec<(&'static str, u64)>,
    /// Whether the request failed.
    pub error: bool,
}

/// The longest `detail` kept.
pub const MAX_DETAIL_BYTES: usize = 128;

fn unix_nanos() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

fn cut(text: &str) -> String {
    let mut end = text.len().min(MAX_DETAIL_BYTES);
    while !text.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    text.get(..end).unwrap_or_default().to_owned()
}

/// An open span; it is recorded when dropped.
#[must_use = "a span is recorded when it drops"]
pub struct Guard {
    span: Option<Span>,
    started: Instant,
    /// Record even unsampled when at least this long (a root span).
    slow_nanos: Option<u64>,
}

impl Guard {
    /// Adds a numeric attribute.
    pub fn attr(&mut self, key: &'static str, value: u64) {
        if let Some(span) = &mut self.span {
            span.attrs.push((key, value));
        }
    }

    /// Marks the span as a failure.
    pub fn failed(&mut self) {
        if let Some(span) = &mut self.span {
            span.error = true;
        }
    }

    /// Whether this guard will record: false when tracing is off.
    pub fn is_open(&self) -> bool {
        self.span.is_some()
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let Some(mut span) = self.span.take() else {
            return;
        };
        let elapsed = u64::try_from(self.started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        span.duration_nanos = elapsed;
        let keep = match self.slow_nanos {
            Some(slow) => {
                elapsed >= slow || context::with_current(|c| c.is_some_and(|c| c.sampled))
            }
            None => true,
        };
        if keep {
            crate::ring::record(span);
        }
    }
}

fn open(
    name: &'static str,
    detail: &str,
    kind: Kind,
    slow_nanos: Option<u64>,
    root: bool,
) -> Guard {
    let span = context::with_current(|c| {
        let c = c?;
        if !crate::config::enabled() || (!c.sampled && slow_nanos.is_none()) {
            return None;
        }
        Some(Span {
            trace_id: c.trace_id,
            span_id: if root { c.span_id } else { SpanId::generate() },
            parent_id: Some(if root { c.parent_span } else { c.span_id }),
            name,
            detail: cut(detail),
            kind,
            node: crate::log::node().unwrap_or_default().to_owned(),
            start_unix_nanos: unix_nanos(),
            duration_nanos: 0,
            attrs: Vec::new(),
            error: false,
        })
    });
    Guard {
        span,
        started: Instant::now(),
        slow_nanos,
    }
}

/// Opens this node's span for the request: the request's own span id, the
/// caller's span as parent. Recorded when the request was sampled or ran at
/// least the slow threshold; nothing is allocated while tracing is off.
pub fn root(name: &'static str, detail: &str, kind: Kind) -> Guard {
    let slow = crate::config::slow_millis().saturating_mul(1_000_000);
    open(name, detail, kind, Some(slow), true)
}

/// Opens a child span of the request's span: recorded only for a sampled
/// request, nothing allocated otherwise.
pub fn child(name: &'static str, detail: &str, kind: Kind) -> Guard {
    open(name, detail, kind, None, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config, context, ring};
    use std::sync::Mutex;

    /// The switches and the ring are process-wide: these tests take turns.
    static TURN: Mutex<()> = Mutex::new(());

    const TP: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    const TRACE: &str = "4bf92f3577b34da6a3ce929d0e0e4736";

    fn fresh() -> std::sync::MutexGuard<'static, ()> {
        let turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        config::set_enabled(true);
        config::set_sample_rate(0.0);
        config::set_slow_millis(1_000);
        config::set_ring_spans(4_096);
        ring::clear();
        turn
    }

    fn held() -> Vec<Span> {
        ring::by_trace(TraceId::parse(TRACE).expect("trace"))
    }

    #[test]
    fn a_sampled_request_records_a_root_and_its_children() {
        let _t = fresh();
        {
            let _ctx = context::scope_from_headers(Some(TP), Some("op"), None);
            let _root = root("rest", "GET", Kind::Server);
            {
                let mut call = child("call", "tail", Kind::Client);
                call.attr("bytes", 7);
            }
            drop(child("call", "newest", Kind::Client));
        }
        let spans = held();
        assert_eq!(spans.len(), 3);
        let root = spans.iter().find(|s| s.name == "rest").expect("root");
        assert_eq!(
            root.parent_id.expect("caller").to_string(),
            "00f067aa0ba902b7"
        );
        assert_eq!(root.kind, Kind::Server);
        let calls: Vec<_> = spans.iter().filter(|s| s.name == "call").collect();
        assert_eq!(calls.len(), 2);
        assert!(
            calls
                .iter()
                .all(|c| c.parent_id == Some(root.span_id) && c.kind == Kind::Client)
        );
        assert_eq!(calls[0].detail, "tail");
        assert_eq!(calls[0].attrs, [("bytes", 7)]);
        assert!(root.start_unix_nanos > 0);
    }

    #[test]
    fn an_unsampled_request_records_nothing_unless_it_was_slow() {
        let _t = fresh();
        let unsampled = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-00";
        {
            let _ctx = context::scope_from_headers(Some(unsampled), None, None);
            let _root = root("rest", "GET", Kind::Server);
            assert!(
                !child("call", "x", Kind::Client).is_open(),
                "a child of an unsampled request"
            );
        }
        assert!(held().is_empty(), "fast and unsampled");
        config::set_slow_millis(0);
        {
            let _ctx = context::scope_from_headers(Some(unsampled), None, None);
            let _root = root("rest", "GET", Kind::Server);
        }
        let spans = held();
        assert_eq!(spans.len(), 1, "slow and unsampled: the root only");
        assert_eq!(spans[0].name, "rest");
    }

    #[test]
    fn nothing_is_allocated_or_recorded_while_tracing_is_off() {
        let _t = fresh();
        config::set_enabled(false);
        let _ctx = context::scope_from_headers(Some(TP), None, None);
        let mut guard = root("rest", "GET", Kind::Server);
        assert!(!guard.is_open());
        guard.attr("a", 1);
        guard.failed();
        drop(guard);
        drop(child("c", "x", Kind::Client));
        assert!(held().is_empty());
    }

    #[test]
    fn a_failed_span_says_so_and_long_details_are_cut() {
        let _t = fresh();
        {
            let _ctx = context::scope_from_headers(Some(TP), None, None);
            let mut call = child("call", &"é".repeat(300), Kind::Internal);
            call.failed();
        }
        let spans = held();
        assert!(spans[0].error);
        assert!(spans[0].detail.len() <= MAX_DETAIL_BYTES);
        assert_eq!(Kind::Internal.name(), "internal");
        assert_eq!(Kind::Client.name(), "client");
        assert_eq!(Kind::Server.name(), "server");
    }

    #[test]
    fn the_ring_is_bounded_and_evicts_the_oldest() {
        let _t = fresh();
        config::set_ring_spans(3);
        let before = ring::evicted();
        {
            let _ctx = context::scope_from_headers(Some(TP), None, None);
            for i in 0..5u64 {
                let mut g = child("c", "x", Kind::Internal);
                g.attr("i", i);
            }
        }
        let spans = held();
        assert_eq!(spans.len(), 3);
        assert_eq!(spans[0].attrs, [("i", 2)], "the two oldest were dropped");
        assert_eq!(ring::evicted() - before, 2);
        assert_eq!(ring::len(), 3);
        config::set_ring_spans(0);
        let _ctx = context::scope_from_headers(Some(TP), None, None);
        drop(child("c", "x", Kind::Internal));
        assert_eq!(ring::len(), 0, "a ring of zero holds nothing");
    }

    #[test]
    fn a_request_without_a_traceparent_is_sampled_by_the_rate() {
        let _t = fresh();
        let sampled = || {
            let _ctx = context::scope_from_headers(None, None, None);
            context::with_current(|c| c.is_some_and(|c| c.sampled))
        };
        assert!(!sampled(), "rate 0");
        config::set_sample_rate(1.0);
        assert!(sampled(), "rate 1");
        config::set_enabled(false);
        assert!(!sampled(), "off");
        config::set_enabled(true);
        let adopted = context::scope_from_headers(Some(TP), None, None);
        config::set_sample_rate(0.0);
        assert!(
            context::with_current(|c| c.is_some_and(|c| c.sampled)),
            "an incoming flag wins"
        );
        drop(adopted);
    }

    #[test]
    fn head_sampling_follows_the_rate_and_only_while_enabled() {
        let _t = fresh();
        assert!(!config::sample_new_request(), "rate 0");
        config::set_sample_rate(1.0);
        assert!(config::sample_new_request());
        config::set_sample_rate(f64::NAN);
        assert!(!config::sample_new_request());
        config::set_sample_rate(2.0);
        assert!(config::sample_new_request(), "clamped to 1");
        config::set_sample_rate(0.5);
        let sampled = (0..2_000).filter(|_| config::sample_new_request()).count();
        assert!((700..1_300).contains(&sampled), "{sampled} of 2000 at 0.5");
        config::set_enabled(false);
        assert!(!config::sample_new_request(), "off");
    }
}
