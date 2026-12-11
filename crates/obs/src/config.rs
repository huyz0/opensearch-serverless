//! The tracing switches, read on the request path with one relaxed load
//! each. The node sets them from persisted cluster settings
//! (`serverless.tracing.*`); this crate reads no environment.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

static ENABLED: AtomicBool = AtomicBool::new(false);
static SAMPLE_PER_MILLION: AtomicU64 = AtomicU64::new(0);
static SLOW_MILLIS: AtomicU64 = AtomicU64::new(1_000);
static RING_SPANS: AtomicUsize = AtomicUsize::new(4_096);

/// Whether spans are recorded at all. Off by default: a request then
/// allocates no span.
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Turns span recording on or off.
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

/// Sets the head-sampling rate for requests that arrive without a sampled
/// flag: a fraction in `0.0..=1.0`, clamped.
pub fn set_sample_rate(rate: f64) {
    let rate = if rate.is_nan() {
        0.0
    } else {
        rate.clamp(0.0, 1.0)
    };
    SAMPLE_PER_MILLION.store((rate * 1_000_000.0) as u64, Ordering::Relaxed);
}

/// Sets the head-sampling rate in spans per million requests, at most
/// 1,000,000.
pub fn set_sample_per_million(rate: u64) {
    SAMPLE_PER_MILLION.store(rate.min(1_000_000), Ordering::Relaxed);
}

/// Decides head sampling for a request that started here: always false
/// while tracing is off or the rate is 0.
pub fn sample_new_request() -> bool {
    if !enabled() {
        return false;
    }
    let rate = SAMPLE_PER_MILLION.load(Ordering::Relaxed);
    rate > 0 && crate::ids::next_u64() % 1_000_000 < rate
}

/// The duration from which an unsampled request is kept as a root span.
pub fn slow_millis() -> u64 {
    SLOW_MILLIS.load(Ordering::Relaxed)
}

/// Sets the slow threshold in milliseconds.
pub fn set_slow_millis(millis: u64) {
    SLOW_MILLIS.store(millis, Ordering::Relaxed);
}

/// How many spans the local ring holds.
pub fn ring_spans() -> usize {
    RING_SPANS.load(Ordering::Relaxed)
}

/// Sets the ring bound; a smaller ring drops its oldest spans on the next
/// record.
pub fn set_ring_spans(spans: usize) {
    RING_SPANS.store(spans, Ordering::Relaxed);
}
