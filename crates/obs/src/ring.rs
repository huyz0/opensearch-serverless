//! This node's bounded memory of recent spans, read by `GET /_trace/{id}`.

use crate::span::Span;
use crate::trace::TraceId;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

static RING: Mutex<VecDeque<Span>> = Mutex::new(VecDeque::new());
static EVICTED: AtomicU64 = AtomicU64::new(0);

/// Keeps `span`, dropping the oldest spans past the configured bound.
pub fn record(span: Span) {
    crate::export::offer(&span);
    let bound = crate::config::ring_spans();
    let mut ring = RING.lock().unwrap_or_else(PoisonError::into_inner);
    if bound == 0 {
        ring.clear();
        return;
    }
    while ring.len() >= bound {
        ring.pop_front();
        EVICTED.fetch_add(1, Ordering::Relaxed);
    }
    ring.push_back(span);
}

/// The spans held for `trace`, oldest first.
pub fn by_trace(trace: TraceId) -> Vec<Span> {
    let ring = RING.lock().unwrap_or_else(PoisonError::into_inner);
    ring.iter()
        .filter(|s| s.trace_id == trace)
        .cloned()
        .collect()
}

/// How many spans are held.
pub fn len() -> usize {
    RING.lock().unwrap_or_else(PoisonError::into_inner).len()
}

/// Spans dropped from the ring since start because it was full.
pub fn evicted() -> u64 {
    EVICTED.load(Ordering::Relaxed)
}

/// Empties the ring.
pub fn clear() {
    RING.lock().unwrap_or_else(PoisonError::into_inner).clear();
}
