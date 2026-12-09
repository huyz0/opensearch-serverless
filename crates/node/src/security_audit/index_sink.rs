//! The `internal_opensearch` audit sink: events gather for one window and go
//! to the node's own indexes as one bulk, so the cost is at most one write a
//! node a window and nothing at all while no event arrives
//! ([ADR 0171](../../../../docs/adr/0171-audit-parity-stored-config-and-bounded-sinks.md)).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use oss_ext::doc_sink::{Doc, DocSink};

use crate::security_runtime::SecurityRuntime;

/// The most events one window indexes.
pub const WINDOW_CAP: usize = 1000;

/// The most failed-login and bad-header events one window indexes, so an
/// unauthenticated flood cannot crowd out the events behind it.
pub const TROUBLE_CAP: usize = 50;

/// The most document read and write compliance events one window indexes,
/// so per-document events cannot crowd out the events behind them.
pub const COMPLIANCE_CAP: usize = 500;

/// The most bytes of lines one window holds, so a webhook body stays under
/// its 1 MiB bound and is never refused whole.
pub const WINDOW_BYTES: usize = 768 * 1024;

/// One event waiting for the window: its category and its JSON line.
pub type Pending = (&'static str, String);

/// Counters the sink keeps, shown by `GET audit`.
#[derive(Debug, Default)]
pub struct Counters {
    /// Events indexed.
    pub indexed: AtomicU64,
    /// Events past a window's cap.
    pub dropped_window_cap: AtomicU64,
    /// Events the bulk refused or failed.
    pub dropped_sink_failed: AtomicU64,
    /// Events that had no index to go to (the node holds no writer).
    pub not_indexed: AtomicU64,
}

/// The sink the batcher writes through, attached once the node has one.
pub type Slot = Arc<OnceLock<Arc<dyn DocSink>>>;

/// The day `millis` falls on, as `YYYY.MM.DD` (UTC).
#[must_use]
// ARITH: the day count is a u64 of milliseconds over 86,400,000, far inside i64, so every term stays under 2^40.
#[allow(clippy::arithmetic_side_effects)]
pub fn day(millis: u64) -> String {
    let days = i64::try_from(millis / 86_400_000).unwrap_or(0);
    // Howard Hinnant's civil-from-days.
    let z = days.saturating_add(719_468);
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { year + 1 } else { year };
    // ALLOC: one name a window.
    format!("security-auditlog-{year:04}.{m:02}.{d:02}")
}

fn trouble(category: &str) -> bool {
    matches!(category, "FAILED_LOGIN" | "BAD_HEADERS")
}

fn per_document(category: &str) -> bool {
    category.starts_with("COMPLIANCE_DOC_")
}

/// What one window kept and what it refused.
pub struct Window {
    kept: Vec<Doc>,
    trouble: usize,
    documents: usize,
    bytes: usize,
    suppressed: u64,
}

impl Window {
    fn new() -> Self {
        Self {
            // ALLOC: at most WINDOW_CAP documents a window, one window at a time.
            kept: Vec::new(),
            trouble: 0,
            documents: 0,
            bytes: 0,
            suppressed: 0,
        }
    }

    /// Keeps `event` unless the window's caps say no.
    fn push(&mut self, (category, line): Pending) {
        let over = self.kept.len() >= WINDOW_CAP
            || self.bytes.saturating_add(line.len()) > WINDOW_BYTES
            || (trouble(category) && self.trouble >= TROUBLE_CAP)
            || (per_document(category) && self.documents >= COMPLIANCE_CAP);
        if over {
            self.suppressed = self.suppressed.saturating_add(1);
            return;
        }
        if trouble(category) {
            self.trouble = self.trouble.saturating_add(1);
        }
        if per_document(category) {
            self.documents = self.documents.saturating_add(1);
        }
        self.bytes = self.bytes.saturating_add(line.len());
        self.kept.push(Doc {
            id: None,
            source: line.into_bytes(),
        });
    }
}

/// Writes one window to `sink` and counts what happened.
fn flush(window: Window, now: u64, slot: &Slot, counters: &Counters) {
    let Window {
        mut kept,
        suppressed,
        ..
    } = window;
    counters
        .dropped_window_cap
        .fetch_add(suppressed, Ordering::Relaxed);
    if suppressed > 0 {
        // ALLOC: one summary line a window that dropped events.
        let line = format!(
            "{{\"audit_category\":\"AUDIT_EVENTS_DROPPED\",\"audit_timestamp\":{now},\"count\":{suppressed}}}"
        );
        kept.push(Doc {
            id: None,
            source: line.into_bytes(),
        });
    }
    let n = u64::try_from(kept.len()).unwrap_or(u64::MAX);
    let Some(sink) = slot.get() else {
        counters.not_indexed.fetch_add(n, Ordering::Relaxed);
        return;
    };
    match sink.index(&day(now), &kept) {
        Ok(results) => {
            let good = results.iter().filter(|r| r.status < 300).count();
            let good = u64::try_from(good).unwrap_or(0);
            counters.indexed.fetch_add(good, Ordering::Relaxed);
            counters
                .dropped_sink_failed
                .fetch_add(n.saturating_sub(good), Ordering::Relaxed);
        }
        Err(_) => {
            counters.dropped_sink_failed.fetch_add(n, Ordering::Relaxed);
        }
    }
}

/// Blocks while there is no event (an idle node does nothing), then gathers
/// for one window. `None` once the senders are gone.
pub fn gather(rx: &Receiver<Pending>, runtime: &Arc<SecurityRuntime>) -> Option<Window> {
    let first = rx.recv().ok()?;
    let secs = runtime.current().audit_window_secs;
    let deadline = Instant::now()
        .checked_add(Duration::from_secs(secs))
        .unwrap_or_else(Instant::now);
    let mut window = Window::new();
    window.push(first);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match rx.recv_timeout(left) {
            Ok(event) => window.push(event),
            Err(RecvTimeoutError::Timeout) => break,
            Err(RecvTimeoutError::Disconnected) => return Some(window),
        }
    }
    Some(window)
}

/// The batcher: one window at a time, written through the sink.
pub fn run(
    rx: &Receiver<Pending>,
    slot: &Slot,
    clock: &(dyn Fn() -> u64 + Send + Sync),
    runtime: &Arc<SecurityRuntime>,
    counters: &Counters,
) {
    while let Some(window) = gather(rx, runtime) {
        flush(window, clock(), slot, counters);
    }
}

impl Window {
    /// The window's lines as one body: a JSON array of the events kept, and a
    /// summary event when some were dropped.
    #[must_use]
    pub fn body(&self, now: u64) -> Vec<u8> {
        // ALLOC: one body a window, at most WINDOW_CAP lines.
        let mut out = vec![b'['];
        for (i, doc) in self.kept.iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            out.extend_from_slice(doc.source.trim_ascii_end());
        }
        if self.suppressed > 0 {
            if !self.kept.is_empty() {
                out.push(b',');
            }
            out.extend_from_slice(
                format!(
                    "{{\"audit_category\":\"AUDIT_EVENTS_DROPPED\",\"audit_timestamp\":{now},\"count\":{}}}",
                    self.suppressed
                )
                .as_bytes(),
            );
        }
        out.push(b']');
        out
    }

    /// Events kept.
    #[must_use]
    pub fn len(&self) -> usize {
        self.kept.len()
    }

    /// Whether nothing was kept.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.kept.is_empty()
    }

    /// Events refused for being past a cap.
    #[must_use]
    pub fn suppressed(&self) -> u64 {
        self.suppressed
    }
}

/// Fills `window` from `events` and flushes it once, for a test.
#[cfg(test)]
pub fn flush_once(events: Vec<Pending>, now: u64, slot: &Slot, counters: &Counters) {
    let mut window = Window::new();
    for event in events {
        window.push(event);
    }
    flush(window, now, slot, counters);
}

#[cfg(test)]
mod tests;
