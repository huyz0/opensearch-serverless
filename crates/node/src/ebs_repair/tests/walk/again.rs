//! The repair walk's retries, give-up and winner checks
//! (docs/specs/ebs-repair-walk).

// ARITH: test counts and clock values are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::super::{GRACE, START};
use super::WalkRig;

// docs/specs/ebs-repair-walk AC-4, AC-8
#[test]
fn a_retry_copies_only_the_shards_still_waiting_in_a_kept_chunk() {
    let walk = WalkRig::new(&[(1, &[("u/0", Some("logs")), ("u/1", Some("logs"))])]);
    walk.copies
        .answers
        .lock()
        .unwrap()
        .insert("u/1".to_owned(), Err("fleet"));
    let repair = walk.repair();
    walk.lost(&repair);
    walk.settle(&repair);
    assert_eq!(walk.copied(), ["logs:u/0", "logs:u/1"]);
    walk.copies.answers.lock().unwrap().clear();
    // Past the backoff, within the give-up time.
    walk.rig.now.fetch_add(20_000, Ordering::SeqCst);
    walk.settle(&repair);
    assert_eq!(
        walk.copied(),
        ["logs:u/0", "logs:u/1", "logs:u/1"],
        "u/0 not copied again"
    );
    assert_eq!(walk.pending(), 0);
}

// docs/specs/ebs-repair-walk AC-4, AC-6
#[test]
fn the_give_up_time_counts_from_a_longer_index_grace() {
    let walk = WalkRig::new(&[(1, &[("u/0", Some("slow"))])]);
    walk.give_up.store(5_000, Ordering::SeqCst);
    let slow = u64::try_from(3 * GRACE).unwrap();
    walk.copies
        .graces
        .lock()
        .unwrap()
        .insert("slow".to_owned(), slow);
    let repair = walk.repair();
    walk.lost(&repair);
    walk.rig.now.fetch_add(5_000, Ordering::SeqCst);
    walk.settle(&repair);
    assert_eq!(
        repair.stats().walk.unwrap().gave_up,
        0,
        "still in its grace"
    );
    assert_eq!(walk.pending(), 1);
    walk.rig.now.store(START + 10 + 3 * GRACE, Ordering::SeqCst);
    walk.settle(&repair);
    assert_eq!(walk.copied(), ["slow:u/0"], "copied after its own grace");
    assert_eq!(walk.pending(), 0);
}

/// A node id that `x`'s repair picks over `a`.
pub(super) fn beats_a() -> String {
    (0..1000)
        .map(|n| format!("b{n}"))
        .find(|id| {
            let live = [
                super::super::lease("a", "e-a", START + 100 * GRACE),
                super::super::lease(id, "e", START + 100 * GRACE),
            ];
            crate::ebs_repair::winner("x", &live, START) == Some(id.as_str())
        })
        .expect("some id wins")
}

// docs/specs/ebs-repair-walk AC-5
#[test]
fn a_new_winner_seen_before_the_clear_leaves_the_record_and_the_entry() {
    let walk = WalkRig::new(&[(1, &[("u/0", Some("logs"))])]);
    *walk.copies.hold.lock().unwrap() = true;
    let repair = walk.repair();
    walk.lost(&repair);
    repair.tick();
    let end = Instant::now() + Duration::from_secs(10);
    while walk.copies.entered.load(Ordering::SeqCst) < 1 {
        assert!(Instant::now() < end, "the copy did not start");
        std::thread::yield_now();
    }
    // A node that wins joins while the shard copies.
    let id = beats_a();
    walk.rig
        .fleet
        .live
        .lock()
        .unwrap()
        .push(super::super::lease(&id, "e", START + 100 * GRACE));
    *walk.copies.hold.lock().unwrap() = false;
    walk.copies.held.notify_all();
    // No longer the winner, `a` never takes the walk's report.
    while repair.state.lock().unwrap().job.is_some() {
        assert!(Instant::now() < end, "the walk did not end");
        repair.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    repair.tick();
    assert_eq!(
        walk.record.clears.load(Ordering::SeqCst),
        0,
        "nothing cleared"
    );
    assert_eq!(walk.record.chunks.lock().unwrap().len(), 1);
    assert_eq!(walk.pending(), 1, "the new winner ends it");
    let stats = repair.stats();
    assert_eq!((stats.revived, stats.cleared), (0, 0));
}
