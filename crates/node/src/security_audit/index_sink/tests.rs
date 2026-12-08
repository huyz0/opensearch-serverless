//! The window caps and the counters of the index sink
//! (docs/specs/security-parity/SPEC.md, slice 9).

use std::sync::{Arc, Mutex, OnceLock};

use oss_ext::doc_sink::{Doc, DocResult, DocSink};
use oss_ext::host::HostError;

use super::*;

#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<(String, Vec<String>)>>,
    fail: bool,
}

impl DocSink for Fake {
    fn index(&self, index: &str, docs: &[Doc]) -> Result<Vec<DocResult>, HostError> {
        self.calls.lock().expect("lock").push((
            index.to_owned(),
            docs.iter()
                .map(|d| String::from_utf8_lossy(&d.source).into_owned())
                .collect(),
        ));
        if self.fail {
            return Err(HostError::Failed);
        }
        Ok(docs
            .iter()
            .map(|_| DocResult {
                id: "x".to_owned(),
                status: 201,
            })
            .collect())
    }
}

fn slot(sink: &Arc<Fake>) -> Slot {
    let slot: Slot = Arc::new(OnceLock::new());
    let _ = slot.set(Arc::clone(sink) as Arc<dyn DocSink>);
    slot
}

fn events(category: &'static str, n: usize) -> Vec<Pending> {
    (0..n)
        .map(|i| (category, format!("{{\"n\":{i}}}")))
        .collect()
}

// docs/specs/security-parity AC-42
#[test]
fn a_window_goes_to_the_days_index_as_one_call() {
    let sink = Arc::new(Fake::default());
    let counters = Counters::default();
    // 2026-12-07 10:00 UTC.
    let now = 1_796_637_600_000;
    flush_once(
        events("MISSING_PRIVILEGES", 3),
        now,
        &slot(&sink),
        &counters,
    );
    let calls = sink.calls.lock().expect("lock");
    assert_eq!(calls.len(), 1, "one write a window");
    assert_eq!(calls[0].0, "security-auditlog-2026.12.07");
    assert_eq!(calls[0].1.len(), 3);
    assert_eq!(counters.indexed.load(Ordering::Relaxed), 3);
}

// docs/specs/security-parity AC-42
#[test]
fn a_failed_login_flood_is_capped_and_cannot_crowd_out_other_events() {
    let sink = Arc::new(Fake::default());
    let counters = Counters::default();
    let mut all = events("FAILED_LOGIN", 5000);
    all.extend(events("MISSING_PRIVILEGES", 10));
    flush_once(all, 1_796_637_600_000, &slot(&sink), &counters);
    let calls = sink.calls.lock().expect("lock");
    let docs = &calls[0].1;
    let failed = docs.iter().filter(|d| d.starts_with("{\"n\"")).count();
    assert_eq!(
        failed,
        TROUBLE_CAP + 10,
        "fifty failures and every other event"
    );
    assert_eq!(counters.dropped_window_cap.load(Ordering::Relaxed), 4950);
    assert!(
        docs.last()
            .expect("summary")
            .contains("AUDIT_EVENTS_DROPPED"),
        "the gap is on record: {:?}",
        docs.last()
    );
}

// docs/specs/security-parity AC-42
#[test]
fn the_window_never_holds_more_than_its_cap() {
    let sink = Arc::new(Fake::default());
    let counters = Counters::default();
    flush_once(
        events("GRANTED_PRIVILEGES", WINDOW_CAP + 7),
        0,
        &slot(&sink),
        &counters,
    );
    let calls = sink.calls.lock().expect("lock");
    assert_eq!(
        calls[0].1.len(),
        WINDOW_CAP + 1,
        "the cap and the summary line"
    );
    assert_eq!(counters.dropped_window_cap.load(Ordering::Relaxed), 7);
}

// docs/specs/security-parity AC-42
#[test]
fn a_refused_write_and_a_missing_sink_are_counted_not_silent() {
    let failing = Arc::new(Fake {
        fail: true,
        ..Fake::default()
    });
    let counters = Counters::default();
    flush_once(events("FAILED_LOGIN", 4), 0, &slot(&failing), &counters);
    assert_eq!(counters.dropped_sink_failed.load(Ordering::Relaxed), 4);
    let none: Slot = Arc::new(OnceLock::new());
    flush_once(events("FAILED_LOGIN", 2), 0, &none, &counters);
    assert_eq!(counters.not_indexed.load(Ordering::Relaxed), 2);
}

#[test]
fn the_day_is_the_utc_calendar_day() {
    assert_eq!(day(0), "security-auditlog-1970.01.01");
    assert_eq!(day(951_782_400_000), "security-auditlog-2000.02.29");
    assert_eq!(day(1_796_637_600_000), "security-auditlog-2026.12.07");
}

// docs/specs/security-parity AC-42
#[test]
fn events_waiting_when_a_window_opens_all_go_in_that_window() {
    let (tx, rx) = std::sync::mpsc::sync_channel::<Pending>(8);
    for e in events("FAILED_LOGIN", 3) {
        tx.send(e).expect("send");
    }
    // With the senders gone the window closes at once, so no clock is involved.
    drop(tx);
    let runtime = Arc::new(crate::security_runtime::SecurityRuntime::new());
    let window = gather(&rx, &runtime).expect("a window");
    assert_eq!(window.kept.len(), 3, "one window holds all three");
    assert!(gather(&rx, &runtime).is_none(), "and nothing is left");
}

// docs/specs/security-parity AC-87
#[test]
fn compliance_events_cannot_crowd_out_a_window() {
    let sink = Arc::new(Fake::default());
    let counters = Counters::default();
    let mut all = events("COMPLIANCE_DOC_READ", 900);
    all.extend(events("COMPLIANCE_DOC_WRITE", 100));
    all.extend(events("MISSING_PRIVILEGES", 10));
    all.extend(events("COMPLIANCE_INTERNAL_CONFIG_WRITE", 2));
    flush_once(all, 1_796_637_600_000, &slot(&sink), &counters);
    let calls = sink.calls.lock().expect("lock");
    let kept = calls[0]
        .1
        .iter()
        .filter(|d| d.starts_with("{\"n\""))
        .count();
    assert_eq!(
        kept,
        COMPLIANCE_CAP + 12,
        "five hundred document events and every other event"
    );
    assert_eq!(counters.dropped_window_cap.load(Ordering::Relaxed), 500);
}

// docs/specs/security-parity AC-87
#[test]
fn a_window_is_bounded_by_bytes() {
    let sink = Arc::new(Fake::default());
    let counters = Counters::default();
    let big: Vec<Pending> = (0..400)
        .map(|i| {
            (
                "MISSING_PRIVILEGES",
                format!("{{\"n\":{i},\"pad\":\"{}\"}}", "x".repeat(2040)),
            )
        })
        .collect();
    let mut window = Window::new();
    for event in big.clone() {
        window.push(event);
    }
    let body = window.body(1);
    assert!(body.len() < 1024 * 1024, "{} bytes", body.len());
    assert!(window.len() < 400 && window.len() > 300, "{}", window.len());
    assert_eq!(window.suppressed(), 400 - window.len() as u64);
    flush_once(big, 1_796_637_600_000, &slot(&sink), &counters);
    let calls = sink.calls.lock().expect("lock");
    let total: usize = calls[0].1.iter().map(String::len).sum();
    assert!(total <= WINDOW_BYTES + 200, "{total}");
}
