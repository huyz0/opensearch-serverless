//! docs/specs/ebs-scrub: the scrub's pace and its cursor file.

// ARITH: test sizes and clocks are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use super::scrub::rig;
use crate::local_copy::{SAVE_AFTER, ScrubRun};

const SECOND: Duration = Duration::from_secs(1);

// docs/specs/ebs-scrub AC-5 (pace)
#[test]
fn a_tick_reads_no_more_than_its_rate_and_one_run_and_rate_zero_reads_nothing() {
    let r = rig();
    let mut run = ScrubRun::new(None);
    let now = Instant::now();
    assert_eq!(r.copies.scrub_tick(&mut run, 0, SECOND, now), 0);
    assert_eq!(r.copies.scrub_stats().runs.load(Relaxed), 0, "nothing read");
    let rate = 1_000;
    let read: Vec<u64> = (0..12)
        .map(|i| {
            r.copies
                .scrub_tick(&mut run, rate, SECOND, now + SECOND * i)
        })
        .collect();
    // The run overdraws the first tick; the ticks after pay it back
    // before the walk reads it again.
    let ticks = r.total().div_ceil(rate);
    assert_eq!(read[0], r.total());
    assert!(
        read[1..usize::try_from(ticks).unwrap()]
            .iter()
            .all(|&n| n == 0),
        "{read:?}"
    );
    let total: u64 = read.iter().sum();
    assert!(total <= rate * 12 + r.total(), "{read:?}");
    assert_eq!(total, 2 * r.total(), "walked twice in 12 s: {read:?}");
    // Rate back to 0: nothing more, and no allowance kept.
    assert_eq!(
        r.copies.scrub_tick(&mut run, 0, SECOND, now + SECOND * 12),
        0
    );
    assert_eq!(r.copies.scrub_stats().runs.load(Relaxed), 2);
    // A high rate walks the whole set in one tick.
    let high = r
        .copies
        .scrub_tick(&mut run, 1 << 30, SECOND, now + SECOND * 13);
    assert_eq!(high, r.total());
    assert_eq!(r.copies.scrub_stats().cycles.load(Relaxed), 3);
}

// docs/specs/ebs-scrub AC-9
#[test]
fn a_restart_resumes_at_the_saved_cursor_and_a_torn_file_walks_again() {
    let r = rig();
    let file = r.dir.path().join("scrub.cursor");
    let mut run = ScrubRun::new(Some(file.clone()));
    let now = Instant::now();
    // One run read, the allowance spent: the cursor stands after it.
    assert_eq!(r.copies.scrub_tick(&mut run, 1_000, SECOND, now), r.total());
    let at = run.cursor().cloned();
    assert_eq!(at, Some(("pack/q".to_owned(), r.at, r.total())));
    assert!(!file.exists(), "not written before a minute");
    r.copies
        .scrub_tick(&mut run, 1_000, SECOND, now + SAVE_AFTER);
    // A restart resumes after the run: only the reader's run is left.
    let mut again = ScrubRun::new(Some(file.clone()));
    assert_eq!(again.cursor().cloned(), at);
    assert_eq!(r.copies.scrub_tick(&mut again, 1 << 30, SECOND, now), 0);
    assert_eq!(again.cursor(), None, "the walk ended");
    assert_eq!(std::fs::metadata(&file).unwrap().len(), 0, "an ended walk");
    // Cycles ending where the last write left the cursor write nothing.
    std::fs::remove_file(&file).unwrap();
    for i in 1..=2 {
        let read = r
            .copies
            .scrub_tick(&mut again, 1 << 30, SECOND, now + SECOND * i);
        assert_eq!(read, r.total());
    }
    assert!(!file.exists(), "not written again each cycle");
    // A torn or missing file walks from the start.
    for text in [Some("pack/q\t1"), Some("pack/q\tx\t3\n"), None] {
        match text {
            Some(text) => std::fs::write(&file, text).unwrap(),
            None => std::fs::remove_file(&file).unwrap(),
        }
        let mut torn = ScrubRun::new(Some(file.clone()));
        assert_eq!(torn.cursor(), None, "{text:?}");
        let read = r.copies.scrub_tick(&mut torn, 1 << 30, SECOND, now);
        assert_eq!(read, r.total(), "{text:?}");
    }
}
