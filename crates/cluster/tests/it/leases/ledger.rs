//! docs/specs/lease-heartbeat AC-4: the cap on death verdicts a minute holds
//! across the cluster, taken through one register by compare-and-swap.

use std::sync::atomic::{AtomicUsize, Ordering};

use oss_blob::{BlobStore, S3Op};
use oss_testkit::budget;

use crate::leases::Fleet;

#[test]
fn a_minute_holds_as_many_verdicts_as_the_cap_across_observers_and_frees_them_after() {
    let fleet = Fleet::new();
    let (a, b, c) = (fleet.node(), fleet.node(), fleet.node());
    assert!(a.take_verdict_slot("n1#e", 2).unwrap());
    assert!(
        b.take_verdict_slot("n2#e", 2).unwrap(),
        "another observer, the second slot"
    );
    assert!(
        !c.take_verdict_slot("n3#e", 2).unwrap(),
        "the minute's cap is spent"
    );
    fleet.clock.advance(59_000);
    assert!(
        !c.take_verdict_slot("n3#e", 2).unwrap(),
        "59 s later they are still held"
    );
    fleet.clock.advance(1_000);
    assert!(
        c.take_verdict_slot("n3#e", 2).unwrap(),
        "a minute later the slots are free"
    );
}

#[test]
fn the_watchers_of_one_dead_node_and_a_retry_share_one_slot() {
    let fleet = Fleet::new();
    let watchers = [fleet.node(), fleet.node(), fleet.node()];
    for w in &watchers {
        assert!(w.take_verdict_slot("n1#e1", 2).unwrap(), "the same node");
    }
    assert!(
        watchers[0].take_verdict_slot("n2#e2", 2).unwrap(),
        "its three watchers used one slot, so another death still has one"
    );
    assert!(!watchers[1].take_verdict_slot("n3#e3", 2).unwrap());
    assert!(
        watchers[2].take_verdict_slot("n1#e1", 2).unwrap(),
        "a node that holds a slot keeps it when the minute is full"
    );
}

#[test]
fn a_hundred_observers_racing_for_two_slots_take_no_more_than_two() {
    let fleet = Fleet::new();
    let taken = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for i in 0..100 {
            let node = fleet.node();
            let taken = &taken;
            scope.spawn(move || {
                if node
                    .take_verdict_slot(&format!("n{i}#e"), 2)
                    .unwrap_or(false)
                {
                    taken.fetch_add(1, Ordering::SeqCst);
                }
            });
        }
    });
    let taken = taken.load(Ordering::SeqCst);
    assert!((1..=2).contains(&taken), "took {taken}");
    let after = fleet.node();
    assert_eq!(
        after.take_verdict_slot("late#e", 2).unwrap(),
        taken < 2,
        "the register agrees with the count taken"
    );
}

#[test]
fn a_slot_costs_one_read_and_one_write_by_create_or_swap_and_a_spent_minute_one_read() {
    let fleet = Fleet::new();
    let node = fleet.node();
    let cost = |who: &str| {
        let (gets, puts) = (fleet.count(S3Op::Get), fleet.count(S3Op::Put));
        assert!(node.take_verdict_slot(who, 2).unwrap());
        (fleet.count(S3Op::Get) - gets, fleet.count(S3Op::Put) - puts)
    };
    let (gets, puts) = cost("n1#e1");
    budget::check(
        "lease.heartbeat.verdict.slot_requests",
        gets + puts,
        &format!("{gets} GETs and {puts} PUTs"),
    );
    assert_eq!(cost("n2#e2"), (1, 1), "a swap is as dear as a create");
    let (gets, puts) = (fleet.count(S3Op::Get), fleet.count(S3Op::Put));
    assert!(!node.take_verdict_slot("n3#e3", 2).unwrap());
    assert_eq!(
        fleet.count(S3Op::Get) - gets,
        1,
        "a spent minute is one read"
    );
    assert_eq!(fleet.count(S3Op::Put) - puts, 0);
    assert_eq!(fleet.count(S3Op::List), 0);
}

#[test]
fn a_peer_with_a_fast_clock_cannot_hold_slots_past_a_window_or_break_the_order() {
    let fleet = Fleet::new();
    let node = fleet.node();
    assert!(node.take_verdict_slot("n1#e", 2).unwrap());
    // As if another node's clock ran ahead of this one.
    fleet.clock.advance(-5_000);
    assert!(
        node.take_verdict_slot("n2#e", 2).unwrap(),
        "a time ahead of this clock still orders before the next"
    );
    assert!(!node.take_verdict_slot("n3#e", 2).unwrap(), "both count");
    fleet.clock.advance(70_000);
    assert!(node.take_verdict_slot("n3#e", 2).unwrap(), "both aged out");
}

/// Moves the register at `key` to a new generation with the same value,
/// as another observer's verdict would.
fn bump(store: &oss_blob::Emulator, key: &str) {
    let mut buf = vec![0u8; 1 << 16];
    let read = store.read_register(key, &mut buf).unwrap().unwrap();
    store
        .swap_register(key, read.generation, &buf[..read.len])
        .unwrap();
}

#[test]
fn a_slot_lost_to_a_moving_register_three_times_is_refused_after_three_reads() {
    let fleet = Fleet::new();
    assert!(fleet.node().take_verdict_slot("n1#e", 3).unwrap());
    let racing = crate::leases::Racing::new(fleet.store.clone());
    let node = fleet.node_on(racing.clone());
    let key = format!("{}cluster/members/members-verdicts", crate::leases::BASE);
    let (inner, watched) = (fleet.store.clone(), key.clone());
    let swaps = std::sync::Arc::new(AtomicUsize::new(0));
    // The requests the competing writes send, kept apart from the node's.
    let theirs = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (counted, bumped) = (swaps.clone(), theirs.clone());
    racing.set(move |k| {
        if k == watched {
            counted.fetch_add(1, Ordering::SeqCst);
            let before = inner.meter().count(S3Op::Get) + inner.meter().count(S3Op::Put);
            bump(&inner, &watched);
            let after = inner.meter().count(S3Op::Get) + inner.meter().count(S3Op::Put);
            bumped.fetch_add(after - before, Ordering::SeqCst);
        }
    });
    let reads = node.lease_reads().count(oss_cluster::LeaseRead::Verdict);
    let sent = fleet.count(S3Op::Get) + fleet.count(S3Op::Put);
    assert!(
        !node.take_verdict_slot("n2#e", 3).unwrap(),
        "every swap lost: no slot"
    );
    assert_eq!(swaps.load(Ordering::SeqCst), 3, "three swaps tried");
    assert_eq!(
        node.lease_reads().count(oss_cluster::LeaseRead::Verdict) - reads,
        3,
        "one register read a try"
    );
    let ours =
        fleet.count(S3Op::Get) + fleet.count(S3Op::Put) - sent - theirs.load(Ordering::SeqCst);
    // The emulator answers a swap over a generation it has seen superseded
    // without a request, so each lost try shows as its one read.
    assert_eq!(ours, 3, "a read a try, by the store's meter");
    *racing.hook.lock().unwrap() = None;
    assert!(
        node.take_verdict_slot("n2#e", 3).unwrap(),
        "a still register gives the slot"
    );
}

#[test]
fn a_cap_that_drops_after_a_verdict_counts_the_slots_already_taken() {
    // 150 members allow three verdicts a minute; after one, 149 allow two.
    let fleet = Fleet::new();
    let node = fleet.node();
    assert!(node.take_verdict_slot("n1#e", 3).unwrap());
    assert!(node.take_verdict_slot("n2#e", 2).unwrap(), "two of two");
    assert!(
        !node.take_verdict_slot("n3#e", 2).unwrap(),
        "the third is refused at the smaller cap"
    );
    assert!(
        node.take_verdict_slot("n1#e", 2).unwrap(),
        "a held slot stays held"
    );
}
