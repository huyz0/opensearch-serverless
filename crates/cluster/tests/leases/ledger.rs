//! docs/specs/lease-heartbeat AC-4: the cap on death verdicts a minute holds
//! across the cluster, taken through one register by compare-and-swap.

use std::sync::atomic::{AtomicUsize, Ordering};

use oss_blob::S3Op;
use oss_testkit::budget;

use crate::Fleet;

#[test]
fn a_minute_holds_as_many_verdicts_as_the_cap_across_observers_and_frees_them_after() {
    let fleet = Fleet::new();
    let (a, b, c) = (fleet.node(), fleet.node(), fleet.node());
    assert!(a.take_verdict_slot(2).unwrap());
    assert!(
        b.take_verdict_slot(2).unwrap(),
        "another observer, the second slot"
    );
    assert!(
        !c.take_verdict_slot(2).unwrap(),
        "the minute's cap is spent"
    );
    assert!(!a.take_verdict_slot(2).unwrap());
    fleet.clock.advance(59_000);
    assert!(
        !c.take_verdict_slot(2).unwrap(),
        "59 s later they are still held"
    );
    fleet.clock.advance(1_000);
    assert!(
        c.take_verdict_slot(2).unwrap(),
        "a minute later the slots are free"
    );
}

#[test]
fn a_hundred_observers_racing_for_two_slots_take_no_more_than_two() {
    let fleet = Fleet::new();
    let taken = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..100 {
            let node = fleet.node();
            let taken = &taken;
            scope.spawn(move || {
                if node.take_verdict_slot(2).unwrap_or(false) {
                    taken.fetch_add(1, Ordering::SeqCst);
                }
            });
        }
    });
    let taken = taken.load(Ordering::SeqCst);
    assert!((1..=2).contains(&taken), "took {taken}");
    let after = fleet.node();
    assert_eq!(
        after.take_verdict_slot(2).unwrap(),
        taken < 2,
        "the register agrees with the count taken"
    );
}

#[test]
fn a_slot_costs_one_read_and_one_write_and_a_spent_minute_one_read() {
    let fleet = Fleet::new();
    let node = fleet.node();
    let (gets, puts) = (fleet.count(S3Op::Get), fleet.count(S3Op::Put));
    assert!(node.take_verdict_slot(1).unwrap());
    let (gets_taken, puts_taken) = (fleet.count(S3Op::Get) - gets, fleet.count(S3Op::Put) - puts);
    budget::check(
        "lease.heartbeat.verdict.slot_requests",
        gets_taken + puts_taken,
        &format!("{gets_taken} GETs and {puts_taken} PUTs"),
    );
    let (gets, puts) = (fleet.count(S3Op::Get), fleet.count(S3Op::Put));
    assert!(!node.take_verdict_slot(1).unwrap());
    assert_eq!(
        fleet.count(S3Op::Get) - gets,
        1,
        "a spent minute is one read"
    );
    assert_eq!(fleet.count(S3Op::Put) - puts, 0);
    assert_eq!(fleet.count(S3Op::List), 0);
}
