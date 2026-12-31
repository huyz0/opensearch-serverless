//! Reduce and idle-core tests for the segment slices. Compiled only under `#[cfg(test)]`.

use super::*;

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
