//! docs/specs/ebs-recopy-time AC-4: the two-class pace on a fake clock (`#[cfg(test)]` only).

// ARITH: test sizes and times are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use super::*;

const MIB: u64 = 1 << 20;
const RATE: u64 = 8 * MIB;
const CHUNK: u64 = 64 << 10;

#[derive(Default)]
struct Fake {
    now: Mutex<Duration>,
}

impl PaceClock for Arc<Fake> {
    fn now(&self) -> Duration {
        *self.now.lock().unwrap()
    }

    fn sleep(&self, d: Duration) {
        let mut now = self.now.lock().unwrap();
        *now = now.saturating_add(d);
    }
}

/// Runs the classes in `busy` as copiers that each charge a chunk as soon
/// as the last is due, for `secs` simulated seconds, and returns the
/// bytes each class moved, publish first.
fn run(pace: &TwoClassPace<Arc<Fake>>, busy: &[Class], secs: u64) -> [u64; 2] {
    let copiers: Vec<_> = busy.iter().map(|c| (*c, Duration::ZERO)).collect();
    run_with(pace, &copiers, secs)
}

/// As [`run`], each copier waiting at least its own gap between chunks,
/// and checking that at no instant more bytes were due than the rate
/// allows since the start, a few chunks aside.
fn run_with(pace: &TwoClassPace<Arc<Fake>>, copiers: &[(Class, Duration)], secs: u64) -> [u64; 2] {
    let end = Duration::from_secs(secs);
    let mut ready: Vec<(Duration, Class, Duration)> = copiers
        .iter()
        .map(|(c, gap)| (Duration::ZERO, *c, *gap))
        .collect();
    let mut moved = [0_u64; 2];
    let mut dues: Vec<Duration> = Vec::new();
    for _ in 0..10_000_000 {
        ready.sort_by_key(|(at, _, _)| *at);
        let (at, class, gap) = ready[0];
        if at >= end {
            dues.sort();
            let slack = CHUNK * copiers.len() as u64;
            for (n, due) in dues.iter().enumerate() {
                let bytes = (n as u64 + 1) * CHUNK;
                let allowed = pace.rate() as f64 * due.as_secs_f64();
                assert!(
                    bytes as f64 <= allowed + slack as f64,
                    "{bytes} B due by {due:?}"
                );
            }
            return moved;
        }
        *pace.clock.now.lock().unwrap() = at;
        let (due, _) = pace.reserve(class, CHUNK).expect("paced");
        if due <= end {
            moved[class.index()] += CHUNK;
            dues.push(due);
        }
        ready[0].0 = due.max(at + gap);
    }
    panic!("the pace never moved the clock past {end:?}");
}

fn pace(cap: u64) -> TwoClassPace<Arc<Fake>> {
    TwoClassPace::new(RATE, cap, Arc::new(Fake::default()))
}

/// Within a second of credit and a chunk of `per`.
fn about(moved: u64, per_second: u64, secs: u64) -> bool {
    let want = per_second * secs;
    moved + 2 * CHUNK >= want && moved <= want + per_second + 2 * CHUNK
}

#[test]
fn both_busy_publish_gets_the_rate_less_the_floor_and_bulk_the_floor() {
    let pace = pace(0);
    let secs = 20;
    let [publish, bulk] = run(&pace, &[Class::Publish, Class::Bulk], secs);
    let floor = RATE / BULK_FLOOR_PARTS;
    assert!(about(publish, RATE - floor, secs), "publish {publish}");
    assert!(about(bulk, floor, secs), "bulk {bulk}");
    assert!(
        publish + bulk <= RATE * (secs + 1),
        "total {}",
        publish + bulk
    );
}

#[test]
fn a_class_alone_takes_the_whole_rate() {
    for class in [Class::Publish, Class::Bulk] {
        let moved = run(&pace(0), &[class], 20)[class.index()];
        assert!(about(moved, RATE, 20), "{class:?} {moved}");
    }
}

#[test]
fn several_copiers_of_both_classes_never_pass_the_rate() {
    let pace = pace(0);
    let busy = [Class::Publish; 4]
        .into_iter()
        .chain([Class::Bulk; 2])
        .collect::<Vec<_>>();
    let secs = 20;
    let [publish, bulk] = run(&pace, &busy, secs);
    assert!(
        publish + bulk <= RATE * (secs + 1),
        "total {}",
        publish + bulk
    );
    assert!(
        bulk + 2 * CHUNK >= RATE / BULK_FLOOR_PARTS * secs,
        "bulk {bulk}"
    );
    assert!(
        publish + 4 * CHUNK >= (RATE - RATE / BULK_FLOOR_PARTS) * secs,
        "publish {publish}"
    );
}

#[test]
fn a_bulk_cap_below_the_floor_leaves_the_rest_to_publish() {
    let [publish, bulk] = run(&pace(MIB), &[Class::Publish, Class::Bulk], 20);
    assert!(about(bulk, MIB, 20), "bulk {bulk}");
    assert!(about(publish, RATE - MIB, 20), "publish {publish}");
}

#[test]
fn a_light_publish_load_leaves_the_rest_to_bulk() {
    // Publish wants a chunk every 50 ms: 1.25 MiB/s.
    let copiers = [
        (Class::Publish, Duration::from_millis(50)),
        (Class::Bulk, Duration::ZERO),
    ];
    let [publish, bulk] = run_with(&pace(0), &copiers, 20);
    let wanted = CHUNK * 20;
    assert!(about(publish, wanted, 20), "publish {publish}");
    // The rest, less the eighth kept for publishing to grow into.
    let rest = RATE - wanted - RATE / 8;
    assert!(bulk + RATE / 4 >= rest * 20, "bulk {bulk} of {}", rest * 20);
}

#[test]
fn the_bulk_cap_bounds_bulk_even_alone() {
    let moved = run(&pace(MIB), &[Class::Bulk], 20)[Class::Bulk.index()];
    assert!(about(moved, MIB, 20), "{moved}");
}

#[test]
fn a_new_rate_forgets_what_was_charged_and_zero_paces_nothing() {
    let pace = pace(0);
    let _ = run(&pace, &[Class::Bulk], 2);
    pace.set_rates(0, 0);
    assert!(pace.reserve(Class::Bulk, CHUNK).is_none());
    pace.set_rates(RATE, 0);
    let now = pace.clock.now();
    let (due, _) = pace.reserve(Class::Publish, RATE).expect("paced");
    assert_eq!(due, now + Duration::from_secs(1));
}

#[test]
fn a_class_pace_charges_its_own_class() {
    let shared = Arc::new(pace(0));
    ClassPace::new(Arc::clone(&shared), Class::Bulk).charge(RATE);
    assert_eq!(
        shared.clock.now(),
        Duration::from_secs(1),
        "slept its second"
    );
    let state = shared.state.lock().unwrap();
    assert!(state.last[Class::Bulk.index()].is_some());
    assert!(state.last[Class::Publish.index()].is_none());
}
