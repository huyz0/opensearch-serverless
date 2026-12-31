use oss_stock_wire::common::TimeValue;

use super::{MAX_QUEUED_SOURCE_BYTES, millis};

fn value(duration: i64, unit: u8) -> TimeValue {
    TimeValue { duration, unit }
}

#[test]
fn millis_converts_each_unit_as_time_value_does() {
    let cases = [
        (0, 2_500_000, Some(2)),
        (1, 2_500, Some(2)),
        (2, 7, Some(7)),
        (3, 7, Some(7_000)),
        (4, 7, Some(420_000)),
        (5, 7, Some(25_200_000)),
        (6, 7, Some(604_800_000)),
    ];
    for (unit, duration, expected) in cases {
        assert_eq!(millis(value(duration, unit)), expected, "unit {unit}");
    }
}

#[test]
fn a_negative_time_value_is_no_timeout_in_any_unit() {
    for unit in 0..=6 {
        assert_eq!(millis(value(-1, unit)), None, "unit {unit}");
        assert_eq!(millis(value(-1_000_001, unit)), None, "unit {unit}");
    }
    assert_eq!(millis(value(0, 0)), Some(0), "zero is a time-out of zero");
}

#[test]
fn queued_sources_hold_four_of_the_largest_updates() {
    assert_eq!(MAX_QUEUED_SOURCE_BYTES, 64 << 20);
}
