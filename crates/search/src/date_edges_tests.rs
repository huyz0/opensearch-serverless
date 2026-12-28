//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::*;

fn at(text: &str) -> Option<i64> {
    parse_to_millis(text, false).ok()
}

#[test]
fn an_epoch_millis_number_holds_digits_alone_and_at_most_six_fraction_digits() {
    assert_eq!(at("+5"), None, "a plus sign is not part of the number");
    assert_eq!(at("5a"), None);
    assert_eq!(at("-"), None);
    assert_eq!(at("1.123456"), Some(1), "six fraction digits are the most");
    assert_eq!(at("1.1234567"), None);
    assert_eq!(at("1."), None);
}

#[test]
fn a_zone_offset_runs_to_eighteen_hours_and_fifty_nine_minutes() {
    assert_eq!(parse_zone("+18:00"), Some(18 * 3_600));
    assert_eq!(parse_zone("+19:00"), None);
    assert_eq!(parse_zone("-01:59"), Some(-(3_600 + 59 * 60)));
    assert_eq!(parse_zone("+01:60"), None);
}

#[test]
fn the_twenty_ninth_of_february_belongs_to_leap_years_alone() {
    assert!(at("2024-02-29").is_some());
    assert!(at("2000-02-29").is_some());
    assert!(at("2023-02-29").is_none());
    assert!(at("1900-02-29").is_none());
    assert!(at("2100-02-29").is_none());
}

#[test]
fn a_format_name_is_read_and_quoted_back() {
    for (name, format) in [
        (DEFAULT_FORMAT, DateFormat::Default),
        ("strict_date_optional_time", DateFormat::Iso),
        ("epoch_millis", DateFormat::Epoch),
    ] {
        assert_eq!(DateFormat::of(name), Some(format), "{name}");
        assert_eq!(format.name(), name);
    }
    assert_eq!(DateFormat::of("basic_date"), None);
}

#[test]
fn a_bound_a_forced_format_cannot_read_is_refused_by_that_format() {
    let forced = DateError::Unparsable.into_failure_in("abc", DateFormat::Epoch);
    assert_eq!(forced.kind, "illegal_argument_exception");
    assert_eq!(
        forced.reason,
        "a [range] bound [abc] that [epoch_millis] cannot read is not supported by this node yet"
    );
    let default = DateError::Unparsable.into_failure_in("abc", DateFormat::Default);
    assert_eq!(default.kind, "parse_exception");
}
