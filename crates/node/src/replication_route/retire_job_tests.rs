use super::super::retire_pass::Passed;
use super::*;

#[test]
fn a_pass_runs_on_designation_a_new_epoch_a_wake_or_a_hold_end_only() {
    let mut inner = Inner::default();
    // Not designated, or no map: never.
    assert!(!inner.due(0, false, Some(1)));
    assert!(!inner.due(0, true, None));
    // Designated: at once, then nothing until a trigger.
    assert!(inner.due(1, true, Some(1)));
    inner.passed(
        1,
        Ok(Passed {
            next: Some(100),
            ..Passed::default()
        }),
    );
    assert!(!inner.due(50, true, Some(1)));
    assert!(inner.due(100, true, Some(1)));
    inner.passed(100, Ok(Passed::default()));
    assert!(!inner.due(10_000, true, Some(1)));
    assert!(inner.due(10_000, true, Some(2)));
    inner.passed(10_000, Ok(Passed::default()));
    inner.woken = true;
    assert!(inner.due(10_001, true, Some(2)));
    assert!(!inner.due(10_002, true, Some(2)));
}

#[test]
fn a_lagging_record_is_looked_at_again_soon_and_less_often_each_time() {
    let mut inner = Inner::default();
    assert!(inner.due(0, true, Some(1)));
    let lagging = || {
        Ok(Passed {
            lagging: true,
            ..Passed::default()
        })
    };
    inner.passed(0, lagging());
    assert_eq!(inner.due_at, Some(LAG_MILLIS));
    inner.passed(0, lagging());
    assert_eq!(inner.due_at, Some(2 * LAG_MILLIS));
    // A hold ending sooner wins; a pass without a lag resets the backoff.
    inner.passed(
        0,
        Ok(Passed {
            next: Some(5),
            lagging: true,
            ..Passed::default()
        }),
    );
    assert_eq!(inner.due_at, Some(5));
    inner.passed(0, Ok(Passed::default()));
    inner.passed(0, lagging());
    assert_eq!(inner.due_at, Some(LAG_MILLIS));
    for _ in 1..MAX_LAGS {
        inner.passed(0, lagging());
    }
    assert_eq!(inner.due_at, Some(MAX_RETRY_MILLIS));
}

#[test]
fn failures_back_off_then_wait_for_a_trigger_and_a_new_designation_starts_over() {
    let mut inner = Inner::default();
    assert!(inner.due(0, true, Some(1)));
    inner.passed(0, Err("store down".into()));
    assert_eq!(inner.retry_at, Some(RETRY_MILLIS));
    // A wake does not cut the backoff short.
    inner.woken = true;
    assert!(!inner.due(1, true, Some(1)));
    assert!(inner.due(RETRY_MILLIS, true, Some(1)));
    // A failed move among others fails the pass the same way.
    inner.passed(
        0,
        Ok(Passed {
            failed: Some("x".into()),
            ..Passed::default()
        }),
    );
    assert_eq!(inner.retry_at, Some(2 * RETRY_MILLIS));
    for _ in 2..MAX_FAILURES {
        inner.passed(0, Err("store down".into()));
    }
    // Given up: no time brings a pass, a trigger does.
    assert_eq!(inner.retry_at, None);
    assert!(!inner.due(u64::MAX, true, Some(1)));
    assert!(inner.due(u64::MAX, true, Some(2)));
    // Designated again later: the backoff is forgotten.
    inner.passed(0, Err("store down".into()));
    assert!(!inner.due(0, false, Some(2)));
    assert!(inner.due(0, true, Some(2)));
    assert_eq!(inner.failures, 0);
}

#[test]
fn a_record_left_behind_its_flip_stops_being_looked_at_and_holds_outlive_failures() {
    let mut inner = Inner::default();
    assert!(inner.due(0, true, Some(1)));
    for _ in 0..MAX_LAGS {
        inner.passed(
            0,
            Ok(Passed {
                lagging: true,
                ..Passed::default()
            }),
        );
        assert!(inner.due_at.is_some());
    }
    inner.passed(
        0,
        Ok(Passed {
            lagging: true,
            ..Passed::default()
        }),
    );
    assert_eq!(inner.due_at, None);
    assert!(!inner.due(u64::MAX, true, Some(1)));
    // A hold found before a failed read still brings its pass, even once
    // the job gave up.
    inner.passed(
        0,
        Ok(Passed {
            next: Some(1_000_000_000),
            ..Passed::default()
        }),
    );
    for _ in 0..MAX_FAILURES {
        inner.passed(0, Err("store down".into()));
    }
    assert_eq!((inner.retry_at, inner.due_at), (None, Some(1_000_000_000)));
    assert!(!inner.due(999_999_999, true, Some(1)));
    assert!(inner.due(1_000_000_000, true, Some(1)));
}
