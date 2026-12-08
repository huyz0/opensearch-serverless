//! docs/specs/ebs-disk-shed AC-1 and AC-6: the settings, and the tick over
//! a fake holder whose filesystem frees a step at each shed.

// ARITH: small counts, instants and durations in tests.
#![allow(clippy::arithmetic_side_effects)]

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::{MAX_PER_TICK, Shedder, Shedding, idle_after};
use crate::copies_setting::{MIN_SHED_IDLE_MILLIS, SHED_IDLE_ENABLED, SHED_IDLE_MILLIS};
use crate::disk_class::{Marks, Use};

/// Used percent, falling by `step` at each shed while shards are left.
struct Fake {
    used: Mutex<u64>,
    step: u64,
    left: Mutex<usize>,
    asked: Mutex<Vec<Duration>>,
}

impl Fake {
    fn new(used: u64, step: u64, left: usize) -> Self {
        Self {
            used: Mutex::new(used),
            step,
            left: Mutex::new(left),
            asked: Mutex::new(Vec::new()),
        }
    }

    fn shed(&self) -> usize {
        self.asked.lock().unwrap().len()
    }
}

impl Shedding for Fake {
    fn use_now(&self) -> Use {
        let used = *self.used.lock().unwrap();
        Use {
            fs: Some((100 - used, 100)),
            pinned: 0.0,
            evictable: 0,
        }
    }

    fn shed_one(&self, idle: Duration, _now: Instant, _since: Instant) -> bool {
        let mut left = self.left.lock().unwrap();
        if *left == 0 {
            return false;
        }
        *left -= 1;
        self.asked.lock().unwrap().push(idle);
        let mut used = self.used.lock().unwrap();
        *used = used.saturating_sub(self.step);
        true
    }
}

const IDLE: Option<Duration> = Some(Duration::from_secs(600));
const GAP: Duration = Duration::from_secs(10);

// docs/specs/ebs-disk-shed AC-6
#[test]
fn sheds_while_past_high_and_stops_once_below() {
    let at = Instant::now();
    // 93% used, 2 points a shed: 93, 91 shed; 89 is below high (90).
    let fake = Fake::new(93, 2, 100);
    let shedder = Shedder::new(at, GAP);
    assert_eq!(shedder.tick(&fake, Marks::default(), IDLE, at), 2);
    assert_eq!(fake.asked.lock().unwrap()[0], Duration::from_secs(600));
    // Low (86%) or ok: nothing, even a gap later.
    let low = Fake::new(86, 2, 100);
    assert_eq!(
        Shedder::new(at, GAP).tick(&low, Marks::default(), IDLE, at),
        0
    );
    assert_eq!(low.shed(), 0);
    // Flood sheds too; nothing left to shed ends the tick.
    let flood = Fake::new(99, 1, 3);
    assert_eq!(
        Shedder::new(at, GAP).tick(&flood, Marks::default(), IDLE, at),
        3
    );
}

// docs/specs/ebs-disk-shed AC-6
#[test]
fn a_tick_sheds_a_bounded_number_once_a_gap_and_not_when_off() {
    let at = Instant::now();
    let fake = Fake::new(99, 0, 1_000);
    let shedder = Shedder::new(at, GAP);
    assert_eq!(
        shedder.tick(&fake, Marks::default(), IDLE, at),
        MAX_PER_TICK
    );
    // A peer hint within the gap: nothing.
    assert_eq!(shedder.tick(&fake, Marks::default(), IDLE, at + GAP / 2), 0);
    assert_eq!(
        shedder.tick(&fake, Marks::default(), IDLE, at + GAP),
        MAX_PER_TICK
    );
    // Off, or watermarks disabled: nothing.
    assert_eq!(shedder.tick(&fake, Marks::default(), None, at + GAP * 3), 0);
    let disabled = Marks {
        enabled: false,
        ..Marks::default()
    };
    assert_eq!(shedder.tick(&fake, disabled, IDLE, at + GAP * 5), 0);
    assert_eq!(fake.shed(), 2 * MAX_PER_TICK);
}

fn register(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

// docs/specs/ebs-disk-shed AC-1
#[test]
fn the_window_defaults_to_ten_minutes_and_refuses_less_than_a_counted_confirmation() {
    assert!(SHED_IDLE_ENABLED.default());
    assert_eq!(SHED_IDLE_MILLIS.default(), 600_000);
    assert_eq!(MIN_SHED_IDLE_MILLIS, 75_000);
    assert!(SHED_IDLE_MILLIS.parse("74999").is_err());
    assert!(SHED_IDLE_MILLIS.parse("ten").is_err());
    assert_eq!(SHED_IDLE_MILLIS.parse("75000").ok(), Some(75_000));
    assert_eq!(idle_after(&register(&[])), Some(Duration::from_secs(600)));
    assert_eq!(
        idle_after(&register(&[(
            "serverless.copies.shed_idle_after_millis",
            "90000"
        )])),
        Some(Duration::from_secs(90))
    );
    // A refused value reads as the default; the switch turns it off.
    assert_eq!(
        idle_after(&register(&[(
            "serverless.copies.shed_idle_after_millis",
            "10"
        )])),
        Some(Duration::from_secs(600))
    );
    assert_eq!(
        idle_after(&register(&[(
            "serverless.copies.shed_idle.enabled",
            "false"
        )])),
        None
    );
}
