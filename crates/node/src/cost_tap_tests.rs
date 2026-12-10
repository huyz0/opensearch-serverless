//! docs/specs/ebs-cost-meter: the node's exchange counters (`#[cfg(test)]`
//! only).
// ARITH: test counts are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use oss_transport::client::ExchangeTap;

use super::{CostTap, MAX_ACTIONS, OTHER_ACTION, Path};

// docs/specs/ebs-cost-meter AC-2
#[test]
fn bytes_count_by_the_peers_zone_against_the_nodes_and_by_action() {
    let tap = CostTap::new(Some("a"));
    tap.sent(Some("b"), "copy", 100);
    tap.received(Some("b"), "copy", 7);
    tap.sent(Some("a"), "copy", 10);
    tap.sent(None, "copy", 3);
    tap.sent(Some("c"), "read", 50);
    assert_eq!(tap.bytes(Path::CrossZone, Some("copy")), (100, 7));
    assert_eq!(tap.bytes(Path::CrossZone, Some("read")), (50, 0));
    assert_eq!(tap.bytes(Path::CrossZone, None), (150, 7));
    assert_eq!(tap.bytes(Path::SameZone, None), (10, 0));
    assert_eq!(tap.bytes(Path::Unknown, None), (3, 0));
    // A node declaring no zone knows no path.
    let bare = CostTap::new(None);
    bare.sent(Some("a"), "copy", 5);
    assert_eq!(bare.bytes(Path::Unknown, None), (5, 0));
    assert_eq!(bare.bytes(Path::SameZone, None), (0, 0));
    let json = tap.json();
    assert!(
        json.starts_with(r#"{"same_zone":{"sent":10,"received":0,"actions":{"copy":{"sent":10,"received":0}}},"cross_zone":{"sent":150,"received":7,"actions":{"copy":{"sent":100,"received":7},"read":{"sent":50,"received":0}}}"#),
        "{json}"
    );
}

// docs/specs/ebs-cost-meter AC-2
#[test]
fn actions_past_the_table_count_under_other_and_totals_stay_exact() {
    let tap = CostTap::new(Some("a"));
    for i in 0..MAX_ACTIONS + 5 {
        tap.sent(Some("b"), &format!("action-{i}"), 1);
    }
    assert_eq!(tap.bytes(Path::CrossZone, Some(OTHER_ACTION)), (5, 0));
    assert_eq!(tap.bytes(Path::CrossZone, Some("action-0")), (1, 0));
    assert_eq!(
        tap.bytes(Path::CrossZone, None),
        ((MAX_ACTIONS + 5) as u64, 0)
    );
    // Threads racing for the same new action share one slot.
    let tap = std::sync::Arc::new(CostTap::new(Some("a")));
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let tap = std::sync::Arc::clone(&tap);
            std::thread::spawn(move || {
                for _ in 0..100 {
                    tap.sent(Some("b"), "same", 1);
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    assert_eq!(tap.bytes(Path::CrossZone, Some("same")), (800, 0));
    assert_eq!(tap.bytes(Path::CrossZone, None), (800, 0));
}

// docs/specs/ebs-cost-meter AC-10: the tap's cost per call, its action
// behind 40 others (a node calls a few dozen); run with `--ignored
// --nocapture` in release beside the transport's loopback call timing.
#[test]
#[ignore = "a measurement, not a check"]
fn the_tap_costs_per_call_measured() {
    let tap = CostTap::new(Some("a"));
    let names: Vec<String> = (0..40).map(|i| format!("internal:action/{i}")).collect();
    for name in &names {
        tap.sent(Some("a"), name, 1);
    }
    let action = names.last().unwrap();
    let calls = 1_000_000_u64;
    let start = std::time::Instant::now();
    for i in 0..calls {
        tap.sent(Some("b"), action, i & 0xff);
        tap.received(Some("b"), action, 3);
    }
    let elapsed = start.elapsed();
    assert!(tap.bytes(Path::CrossZone, Some(action)).1 == 3 * calls);
    println!(
        "tap: {} ns a call (sent + received, slot 40 of {MAX_ACTIONS})",
        elapsed.as_nanos() / u128::from(calls)
    );
}
