//! Reduce and idle-core tests for the segment slices. Compiled only under `#[cfg(test)]`.

use lucene_search::collector::{ScoringCollector, TopDocsCollector, TotalHitsRelation};
use lucene_search::collectors::CollectorManager;

use super::*;

fn slice(hits: &[(i32, f32)], threshold: u64, window: usize) -> TopDocsCollector {
    let mut c = TopDocsCollector::with_total_hits_threshold(window, threshold);
    for &(doc, score) in hits {
        c.collect(doc, score);
    }
    c
}

// AC-2: the reduce keeps the best window, the lower document among equal
// scores, and sums the counts.
#[test]
fn reduce_keeps_the_best_window_and_sums_the_counts() {
    let manager = TopManager {
        window: 3,
        limit: 100,
    };
    let out = manager
        .reduce(vec![
            slice(&[(0, 1.0), (1, 5.0), (2, 2.0)], 100, 3),
            slice(&[(10, 5.0), (11, 4.0)], 100, 3),
            slice(&[(20, 2.0)], 100, 3),
        ])
        .expect("reduces");
    let docs: Vec<i32> = out.0.iter().map(|h| h.doc_id).collect();
    assert_eq!(docs, [1, 10, 11]);
    assert_eq!(out.1.value, 6);
    assert_eq!(out.1.relation, TotalHitsRelation::EqualTo);
}

// AC-2: one slice that stopped counting makes the total a lower bound.
#[test]
fn reduce_reports_a_lower_bound_when_a_slice_stopped_counting() {
    let manager = TopManager {
        window: 2,
        limit: 3,
    };
    let many: Vec<(i32, f32)> = (0..50).map(|d| (d, 1.0)).collect();
    let out = manager
        .reduce(vec![slice(&many, 3, 2), slice(&[(100, 1.0)], 3, 2)])
        .expect("reduces");
    assert_eq!(out.1.relation, TotalHitsRelation::GreaterThanOrEqualTo);
    assert!(out.1.value >= 3);
}

// AC-4: the slices a search may take are the setting, cut to the cores the
// other searches in flight leave idle; none above the setting, and none
// when the node is busy or the setting is 1. One test: both are process-wide.
#[test]
fn a_search_takes_the_idle_cores_and_no_more() {
    set_max_slices(1);
    assert_eq!(slices_now(), 1);
    set_max_slices(32);
    let cores = cores();
    let cap = memory_cap();
    assert!(cap >= 2, "a hit is larger than a score doc: {cap}");
    assert_eq!(slices_now(), 32.min(cap).min(cores + 1), "an idle node");
    let busy: Vec<InFlight> = (0..cores).map(|_| InFlight::enter()).collect();
    assert_eq!(slices_now(), 1, "every core taken by a search");
    drop(busy);
    set_max_slices(2);
    assert_eq!(slices_now(), 2.min(cap).min(cores + 1));
    set_max_slices(0);
    assert_eq!(max_slices(), 1, "at least one slice");
}
