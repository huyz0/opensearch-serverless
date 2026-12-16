//! The limiter's behaviour: admission, cuts, growth and refusals.

use super::*;

const MS: u64 = MILLI;

fn limiter() -> WriteLimiter {
    // target 100 ms, budget 500 ms, 2 to 10 in flight.
    WriteLimiter::new(100, 500, 2, 10)
}

#[test]
fn writes_up_to_the_limit_are_admitted_and_the_next_is_refused() {
    let l = WriteLimiter::new(100, 500, 1, 3);
    // ALLOC: test data, three permits.
    let held: Vec<_> = (0..3).map(|_| l.admit(0).expect("admitted")).collect();
    let refused = l.admit(0).expect_err("over the limit");
    assert_eq!(refused.retry_after_secs, 1);
    assert!(refused.reason.contains("3 writes already waiting, limit 3"));
    assert_eq!(l.stats().refused, 1);
    drop(held);
    assert_eq!(l.stats().in_flight, 0);
    assert!(l.admit(0).is_ok(), "a dropped permit frees its slot");
}

#[test]
fn a_slow_smoothed_append_cuts_the_limit_by_a_third_and_two_cuts_in_500ms_are_one() {
    let l = limiter();
    l.on_append(0, 200 * MS, true);
    assert_eq!(l.stats().limit, 6, "10 * 2/3 = 6.67");
    l.on_append(400 * MS, 200 * MS, true);
    assert_eq!(l.stats().limit, 6, "inside 500 ms of the last cut");
    l.on_append(600 * MS, 200 * MS, true);
    assert_eq!(l.stats().limit, 4, "6 * 2/3");
}

#[test]
fn a_failed_append_cuts_at_once_and_the_limit_never_passes_the_minimum() {
    let l = limiter();
    let mut now = 0;
    for _ in 0..10 {
        l.on_append(now, MS, false);
        now += SECOND;
    }
    assert_eq!(l.stats().limit, 2);
}

#[test]
fn a_single_slow_sample_among_fast_ones_is_not_a_cut() {
    let l = limiter();
    l.on_append(0, 10 * MS, true);
    // 0.8 * 10 + 0.2 * 300 = 68 ms: under the target.
    l.on_append(SECOND, 300 * MS, true);
    assert_eq!(l.stats().limit, 10);
}

#[test]
fn fast_appends_grow_the_limit_to_the_maximum_and_no_further() {
    let l = limiter();
    l.on_append(0, 200 * MS, true);
    assert_eq!(l.stats().limit, 6);
    // The smoothed time must fall under half the target (50 ms) first.
    let mut now = SECOND;
    for _ in 0..40 {
        l.on_append(now, MS, true);
        now += SECOND;
    }
    assert_eq!(l.stats().limit, 10);
}

#[test]
fn appends_between_half_the_target_and_the_target_grow_it_by_the_additive_step() {
    let l = WriteLimiter::new(100, 500, 2, 100);
    // A failed append at 75 ms cuts 100 to 66.67 and smooths to 75 ms.
    l.on_append(0, 75 * MS, false);
    assert_eq!(l.stats().limit, 66);
    // Each 75 ms success adds 4 / limit, about 0.06 of a slot: thirty
    // of them add about 1.8, where the geometric step would reach 100.
    let mut now = SECOND;
    for _ in 0..30 {
        l.on_append(now, 75 * MS, true);
        now += SECOND;
    }
    assert_eq!(l.stats().limit, 68);
}

#[test]
fn writes_beyond_the_minimum_are_refused_while_appends_exceed_the_budget() {
    let l = limiter();
    // A smoothed 3 s append: over the 500 ms budget.
    l.on_append(0, 3_000 * MS, true);
    let a = l.admit(SECOND).expect("the first is within the minimum");
    let b = l.admit(SECOND).expect("so is the second");
    let refused = l.admit(SECOND).expect_err("the third is beyond it");
    assert_eq!(refused.retry_after_secs, 4, "3 s of pressure, plus one");
    drop((a, b));
}

#[test]
fn the_retry_hint_never_passes_thirty_seconds() {
    let l = limiter();
    l.on_append(0, 600_000 * MS, true);
    let _a = l.admit(SECOND).expect("within the minimum");
    let _b = l.admit(SECOND).expect("within the minimum");
    assert_eq!(l.admit(SECOND).expect_err("refused").retry_after_secs, 30);
}

#[test]
fn a_write_waiting_past_the_target_cuts_the_limit_though_no_append_ended() {
    let l = limiter();
    let _stuck = l.admit(0).expect("admitted");
    assert_eq!(l.stats().limit, 10);
    let _next = l.admit(150 * MS).expect("the limit is cut, not yet met");
    assert_eq!(
        l.stats().limit,
        6,
        "the oldest waited 150 ms, over the 100 ms target"
    );
}

#[test]
fn a_write_waiting_past_the_budget_refuses_new_ones_beyond_the_minimum() {
    let l = limiter();
    let _a = l.admit(0).expect("admitted");
    let _b = l.admit(0).expect("admitted");
    let refused = l.admit(2 * SECOND).expect_err("the oldest has waited 2 s");
    assert_eq!(refused.retry_after_secs, 3);
}

#[test]
fn the_hint_a_refusal_would_give_is_asked_without_refusing() {
    let l = limiter();
    assert_eq!(l.retry_after(0), 1, "no pressure");
    let _a = l.admit(0).expect("admitted");
    assert_eq!(l.retry_after(2 * SECOND), 3, "the oldest has waited 2 s");
    assert_eq!(l.retry_after(500 * SECOND), 30, "never over 30");
}

#[test]
fn a_write_queued_behind_its_pipeline_is_not_a_slow_store() {
    let l = limiter();
    let a = l.admit(0).expect("admitted");
    let b = l.admit(0).expect("admitted");
    a.queued();
    b.queued();
    // Queued 300 ms: over the 100 ms target, but the store is not the cause.
    let c = l.admit(300 * MS).expect("admitted");
    assert_eq!(l.stats().limit, 10, "a queue does not cut the limit");
    // Staged, the write's wait is the store's, from the staging.
    a.staged(300 * MS);
    let _d = l.admit(350 * MS).expect("admitted");
    assert_eq!(l.stats().limit, 10, "staged 50 ms ago");
    let _e = l.admit(450 * MS).expect("admitted");
    assert_eq!(l.stats().limit, 6, "staged 150 ms ago, over the target");
    drop((b, c));
}

#[test]
fn a_queue_older_than_the_budget_refuses_beyond_the_minimum_and_says_so() {
    let l = limiter();
    let a = l.admit(0).expect("admitted");
    let b = l.admit(0).expect("admitted");
    a.queued();
    b.queued();
    let refused = l.admit(2 * SECOND).expect_err("the queue has waited 2 s");
    assert_eq!(refused.retry_after_secs, 3);
    assert!(
        refused.reason.contains("queued behind"),
        "{}",
        refused.reason
    );
    assert!(
        !refused.reason.contains("object store"),
        "{}",
        refused.reason
    );
    assert_eq!(
        l.stats().limit,
        10,
        "refusing a queue does not cut the limit"
    );
    assert_eq!(l.retry_after(2 * SECOND), 3);
}

#[test]
fn the_first_sample_is_taken_whole_and_later_ones_smooth() {
    let l = limiter();
    l.on_append(0, 40 * MS, true);
    assert_eq!(l.stats().append_millis, 40);
    l.on_append(SECOND, 90 * MS, true);
    assert_eq!(l.stats().append_millis, 50, "0.8 * 40 + 0.2 * 90");
}

#[test]
fn a_budget_below_the_target_is_raised_to_it_and_bounds_are_ordered() {
    let l = WriteLimiter::new(1_000, 10, 0, 0);
    assert_eq!(
        l.stats().limit,
        1,
        "the minimum is at least 1 and the maximum its floor"
    );
    let l = WriteLimiter::new(1_000, 10, 1, 10);
    // 900 ms is over the given budget but under the raised one (1 s):
    // a write beyond the minimum is admitted.
    l.on_append(0, 900 * MS, true);
    let _a = l.admit(SECOND).expect("within the minimum");
    let _b = l.admit(SECOND).expect("under the raised budget");
    // 1.5 s smoothed to 1.02 s is over it.
    l.on_append(SECOND, 1_500 * MS, true);
    assert!(l.admit(SECOND).is_err());
}
