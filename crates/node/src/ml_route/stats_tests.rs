//! The predict counters a node keeps, bounded by model and by window.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use std::time::Duration;

use super::{MAX_MODELS, Stats, WINDOW};

#[test]
fn a_failed_predict_counts_as_a_request_and_a_failure() {
    let stats = Stats::default();
    stats.record("m", Duration::from_millis(4), true);
    stats.record("m", Duration::from_millis(2), false);
    stats.record("n", Duration::from_millis(1), false);
    assert_eq!(stats.totals(), (3, 2));
    let (requests, inferences) = stats.of("m").expect("counted");
    assert_eq!(requests["count"], 2);
    assert_eq!(requests["max"], 4.0);
    assert_eq!(requests["min"], 2.0);
    assert_eq!(requests["average"], 3.0);
    assert_eq!(inferences["count"], 1);
    assert_eq!(inferences["p99"], 4.0);
    let (_, none) = stats.of("n").expect("counted");
    assert_eq!(none["count"], 0);
    assert_eq!(none["max"], 0.0);
    assert_eq!(none["p50"], 0.0);
    assert!(stats.of("absent").is_none());
}

#[test]
fn a_model_past_the_bound_drops_the_least_recently_predicted() {
    let stats = Stats::default();
    for i in 0..MAX_MODELS {
        stats.record(&i.to_string(), Duration::from_micros(1), true);
    }
    stats.record("0", Duration::from_micros(1), true);
    stats.record("new", Duration::from_micros(1), true);
    let ids = stats.ids();
    assert_eq!(ids.len(), MAX_MODELS);
    assert!(ids.iter().any(|id| id == "0"), "the latest used stays");
    assert!(ids.iter().any(|id| id == "new"));
    assert!(!ids.iter().any(|id| id == "1"), "the oldest goes");
}

#[test]
fn only_the_latest_window_of_latencies_is_kept() {
    let stats = Stats::default();
    stats.record("m", Duration::from_secs(1), true);
    for _ in 0..WINDOW {
        stats.record("m", Duration::from_millis(1), true);
    }
    let (requests, _) = stats.of("m").expect("counted");
    assert_eq!(requests["count"], WINDOW + 1);
    assert_eq!(
        requests["max"], 1.0,
        "the one-second predict left the window"
    );
}
