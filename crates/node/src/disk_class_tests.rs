//! Tests of the disk class (docs/specs/ebs-disk-weights). `#[cfg(test)]`

use std::collections::BTreeMap;

use oss_format::DiskClass::{self, Flood, High, Low, Ok as Fine};

use super::*;

fn register(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

/// A filesystem of 1,000 units with `used` percent used and no pins.
fn fs(used: f64) -> Use {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let free = ((100.0 - used) * 10_000.0) as u64;
    Use {
        fs: Some((free, 1_000_000)),
        pinned: 0.0,
        evictable: 0,
    }
}

// docs/specs/ebs-disk-weights AC-1
#[test]
fn watermarks_read_as_stock_reads_them() {
    assert_eq!(Marks::read(&register(&[])), Marks::default());
    let ratio = Marks::read(&register(&[(LOW, "0.5"), (HIGH, "60%"), (FLOOD, "0.7")]));
    assert_eq!(
        (ratio.low, ratio.high, ratio.flood),
        (Mark::Used(50.0), Mark::Used(60.0), Mark::Used(70.0))
    );
    let bytes = Marks::read(&register(&[
        (LOW, "100gb"),
        (HIGH, "50gb"),
        (FLOOD, "10gb"),
    ]));
    assert_eq!(
        (bytes.low, bytes.high, bytes.flood),
        (
            Mark::Free(100 << 30),
            Mark::Free(50 << 30),
            Mark::Free(10 << 30)
        )
    );
    let off = Marks::read(&register(&[(ENABLED, "false")]));
    assert!(!off.enabled);
    // Out of order or mixed: stock's defaults, the switch kept.
    let mixed = Marks::read(&register(&[(LOW, "100gb"), (ENABLED, "false")]));
    assert_eq!(
        mixed,
        Marks {
            enabled: false,
            ..Marks::default()
        }
    );
    assert_eq!(Marks::read(&register(&[(LOW, "95%")])), Marks::default());
}

// docs/specs/ebs-disk-weights AC-1
#[test]
fn a_value_or_combination_stock_refuses_is_refused() {
    for (key, bad) in [
        (LOW, "fast"),
        (HIGH, "101%"),
        (FLOOD, "-5%"),
        (LOW, "1.5"),
        (ENABLED, "yes"),
    ] {
        assert!(refusal(key, Some(bad)).is_some(), "{key}={bad}");
    }
    for (key, good) in [
        (LOW, "80%"),
        (HIGH, "0.9"),
        (FLOOD, "20gb"),
        (ENABLED, "false"),
    ] {
        assert_eq!(refusal(key, Some(good)), None, "{key}={good}");
    }
    assert_eq!(refusal(LOW, None), None);
    assert_eq!(refusal("cluster.other", Some("x")), None);
    assert_eq!(check(&register(&[])), Ok(()));
    let over = check(&register(&[(LOW, "92%")])).unwrap_err();
    assert!(
        over.contains("low disk watermark [92%] more than high"),
        "{over}"
    );
    let flood = check(&register(&[(HIGH, "96%")])).unwrap_err();
    assert!(flood.contains("more than flood stage"), "{flood}");
    let mixed = check(&register(&[(LOW, "10gb")])).unwrap_err();
    assert!(mixed.contains("percentage or bytes"), "{mixed}");
    let free = check(&register(&[(LOW, "10gb"), (HIGH, "20gb"), (FLOOD, "5gb")])).unwrap_err();
    assert!(free.contains("less than high"), "{free}");
    assert_eq!(
        check(&register(&[(LOW, "30gb"), (HIGH, "20gb"), (FLOOD, "5gb")])),
        Ok(())
    );
    assert!(names_mark(FLOOD) && !names_mark(ENABLED));
}

// docs/specs/ebs-disk-weights AC-2
#[test]
fn the_raw_class_is_the_worst_of_the_filesystem_and_the_pins() {
    let marks = Marks::default();
    for (used, class) in [
        (0.0, Fine),
        (84.9, Fine),
        (85.0, Low),
        (89.9, Low),
        (90.0, High),
        (95.0, Flood),
        (100.0, Flood),
    ] {
        assert_eq!(raw(fs(used), marks), class, "{used}%");
    }
    let pinned = |share| Use {
        fs: Some((900_000, 1_000_000)),
        pinned: share,
        evictable: 0,
    };
    assert_eq!(raw(pinned(0.0), marks), Fine, "a full cache with no pins");
    assert_eq!(raw(pinned(0.91), marks), High);
    assert_eq!(raw(pinned(1.0), marks), Flood);
    let unread = Use {
        fs: None,
        pinned: 0.86,
        evictable: 0,
    };
    assert_eq!(raw(unread, marks), Low);
    let free = Marks {
        low: Mark::Free(300_000),
        high: Mark::Free(200_000),
        flood: Mark::Free(100_000),
        enabled: true,
    };
    assert_eq!(raw(fs(75.0), free), Low, "250,000 free");
    assert_eq!(
        raw(fs(70.0), free),
        Fine,
        "300,000 free: stock's strict below"
    );
    assert_eq!(raw(fs(95.0), free), Flood);
    assert_eq!(raw(pinned(0.92), free), High, "pins keep stock's shares");
    // A filesystem full of the reader cache, nothing pinned: room.
    let cache = Use {
        fs: Some((10_000, 1_000_000)),
        pinned: 0.0,
        evictable: 980_000,
    };
    assert_eq!(raw(cache, marks), Fine, "a full cache with no pins");
    let half = Use {
        evictable: 50_000,
        ..cache
    };
    assert_eq!(
        raw(half, marks),
        High,
        "94% used with the cache counted free"
    );
    let off = Marks {
        enabled: false,
        ..marks
    };
    assert_eq!(raw(fs(99.0), off), Fine);
}

fn classes(reads: &[f64]) -> Vec<DiskClass> {
    let mut h = Hysteresis::default();
    reads
        .iter()
        .map(|used| h.next(raw(fs(*used), Marks::default())))
        .collect()
}

// docs/specs/ebs-disk-weights AC-2
#[test]
fn a_class_worsens_at_once_and_improves_below_the_next_mark_down_twice() {
    assert_eq!(
        classes(&[89.9, 90.0, 87.0, 85.1, 84.9, 84.9]),
        [Low, High, High, High, High, Fine]
    );
    // One read below low between reads above it starts again.
    assert_eq!(
        classes(&[90.0, 84.0, 86.0, 84.0, 84.0]),
        [High, High, High, High, Fine]
    );
    // Flood is left only below high.
    assert_eq!(
        classes(&[95.0, 92.0, 92.0, 89.0, 89.0]),
        [Flood, Flood, Flood, Flood, Low]
    );
    assert_eq!(classes(&[86.0, 80.0, 80.0]), [Low, Low, Fine]);
}

// docs/specs/ebs-disk-weights AC-2
#[test]
fn a_disk_swinging_around_the_high_mark_changes_class_once_it_is_high() {
    let reads: Vec<f64> = (0..100)
        .map(|i| if i % 2 == 0 { 89.0 } else { 91.0 })
        .collect();
    let seen = classes(&reads);
    let changes = seen.windows(2).filter(|w| w[0] != w[1]).count();
    assert_eq!(seen[0], Low);
    assert_eq!(changes, 1, "{seen:?}");
    assert!(seen[1..].iter().all(|c| *c == High));
}

// docs/specs/ebs-disk-weights AC-2
#[test]
fn rereads_within_a_poll_do_not_count_twice_towards_an_improvement() {
    use std::time::{Duration, Instant};
    let watch = Watch::new(Duration::from_secs(10));
    let t0 = Instant::now();
    let at = |s: u64| t0.checked_add(Duration::from_secs(s)).unwrap();
    let marks = Marks::default();
    assert_eq!(watch.observe(fs(91.0), marks, at(0)), High);
    assert_eq!(watch.observe(fs(80.0), marks, at(1)), High);
    // A hint's reread a moment later does not count.
    assert_eq!(watch.observe(fs(80.0), marks, at(2)), High);
    assert_eq!(watch.observe(fs(80.0), marks, at(11)), Fine);
    // Worse counts at once, however soon.
    assert_eq!(watch.observe(fs(96.0), marks, at(11)), Flood);
}
