//! A cron transition condition: the first minute a five-field expression
//! matches after a moment, in a time zone.

use jiff::civil::{Date, DateTime, Weekday};
use jiff::tz::TimeZone;
use jiff::{Span, Timestamp};

/// How many days past the start a search looks: five years.
const HORIZON_DAYS: i32 = 366 * 5;

/// The values a field allows, as a bit set, each in `low..=high`.
fn field(text: &str, low: u32, high: u32) -> Option<u64> {
    let mut set = 0u64;
    for item in text.split(',') {
        let (base, step) = match item.split_once('/') {
            Some((b, st)) => (b, st.parse::<u32>().ok().filter(|n| *n > 0)?),
            None => (item, 1),
        };
        let (from, to) = if base == "*" {
            (low, high)
        } else if let Some((a, b)) = base.split_once('-') {
            (a.parse().ok()?, b.parse().ok()?)
        } else {
            let n: u32 = base.parse().ok()?;
            (n, if item.contains('/') { high } else { n })
        };
        if from < low || to > high || from > to {
            return None;
        }
        let mut v = from;
        while v <= to {
            set |= 1 << v;
            v = v.saturating_add(step);
        }
    }
    Some(set)
}

/// Whether the field is the bare `*`, which does not restrict the day.
fn open(text: &str) -> bool {
    text == "*"
}

/// The first moment, in epoch milliseconds, strictly after `after_ms` that
/// matches `expression` (minute, hour, day of month, month, day of week) in
/// the zone `timezone`; `None` when either is malformed or nothing matches
/// within five years. As in cron, a day matches when its day of month or its
/// day of week does if both are restricted.
pub(crate) fn next_after(expression: &str, timezone: &str, after_ms: i64) -> Option<i64> {
    let parts: Vec<&str> = expression.split_whitespace().collect();
    let [min, hour, dom, month, dow] = parts[..] else {
        return None;
    };
    let minutes = field(min, 0, 59)?;
    let hours = field(hour, 0, 23)?;
    let days = field(dom, 1, 31)?;
    let months = field(month, 1, 12)?;
    // 7 is Sunday as well as 0
    let weekdays = field(dow, 0, 7)?;
    let weekdays = weekdays | ((weekdays >> 7) & 1);
    let tz = TimeZone::get(timezone).ok()?;
    let after = Timestamp::from_millisecond(after_ms).ok()?;
    let start = tz.to_datetime(after);
    let first: Date = start.date();
    for offset in 0..=HORIZON_DAYS {
        let date = first.checked_add(Span::new().days(offset)).ok()?;
        if months >> date.month() & 1 == 0 {
            continue;
        }
        let day_ok = days >> date.day() & 1 == 1;
        let wd = match date.weekday() {
            Weekday::Sunday => 0,
            other => other.to_sunday_zero_offset(),
        };
        let week_ok = weekdays >> wd & 1 == 1;
        let matches = if !open(dom) && !open(dow) {
            day_ok || week_ok
        } else {
            day_ok && week_ok
        };
        if !matches {
            continue;
        }
        for h in (0..24).filter(|h| hours >> h & 1 == 1) {
            for m in (0..60).filter(|m| minutes >> m & 1 == 1) {
                let civil =
                    DateTime::new(date.year(), date.month(), date.day(), h, m, 0, 0).ok()?;
                let at = tz.to_ambiguous_zoned(civil).compatible().ok()?.timestamp();
                if at > after {
                    return Some(at.as_millisecond());
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::next_after;

    const MIN: i64 = 60_000;
    /// 2024-03-10 00:00:00 UTC.
    const DAY0: i64 = 1_710_028_800_000;

    #[test]
    fn the_next_minute_matching_in_utc_is_found() {
        assert_eq!(
            next_after("30 6 * * *", "UTC", DAY0),
            Some(DAY0 + 390 * MIN)
        );
        // strictly after: at the match itself the next one is a day on
        let at = DAY0 + 390 * MIN;
        assert_eq!(next_after("30 6 * * *", "UTC", at), Some(at + 1440 * MIN));
        assert_eq!(
            next_after("*/15 * * * *", "UTC", DAY0 + 1),
            Some(DAY0 + 15 * MIN)
        );
        assert_eq!(
            next_after("0 0 1 * *", "UTC", DAY0),
            Some(DAY0 + 22 * 1440 * MIN)
        );
    }

    #[test]
    fn day_of_month_and_day_of_week_are_either_when_both_are_set() {
        // 2024-03-10 is a Sunday; the 15th is a Friday. "0 0 15 * 1": the 15th or a Monday.
        assert_eq!(
            next_after("0 0 15 * 1", "UTC", DAY0),
            Some(DAY0 + 1440 * MIN)
        );
        // Sunday is 0 or 7
        assert_eq!(
            next_after("0 12 * * 7", "UTC", DAY0),
            Some(DAY0 + 720 * MIN)
        );
        assert_eq!(
            next_after("0 12 * * 0", "UTC", DAY0),
            Some(DAY0 + 720 * MIN)
        );
    }

    #[test]
    fn a_zone_moves_the_match_and_follows_its_daylight_saving() {
        // 09:00 in Sydney (UTC+11 in March 2024) is 22:00 UTC the day before.
        assert_eq!(
            next_after("0 9 * * *", "Australia/Sydney", DAY0),
            Some(DAY0 + 22 * 60 * MIN)
        );
        assert_eq!(next_after("0 9 * * *", "UTC", DAY0), Some(DAY0 + 540 * MIN));
        // New York springs forward on 2024-03-10: 09:00 that day is UTC-4
        assert_eq!(
            next_after("0 9 * * *", "America/New_York", DAY0),
            Some(DAY0 + 13 * 60 * MIN)
        );
    }

    #[test]
    fn a_malformed_or_never_matching_expression_has_no_time() {
        assert_eq!(next_after("", "UTC", DAY0), None);
        assert_eq!(next_after("* * * *", "UTC", DAY0), None);
        assert_eq!(next_after("60 * * * *", "UTC", DAY0), None);
        assert_eq!(next_after("0 0 * * *", "Nowhere/Land", DAY0), None);
        assert_eq!(next_after("0 0 31 2 *", "UTC", DAY0), None);
    }
}
