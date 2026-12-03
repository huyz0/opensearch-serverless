//! Reading a monitor's schedule string.

/// A period schedule's length in milliseconds; a cron schedule has none.
pub(super) fn period_ms(schedule: &str) -> Option<i64> {
    let mut parts = schedule.split(':');
    let (Some("period"), Some(interval), Some(unit)) = (parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    let unit = match unit {
        "MINUTES" => 60_000_i64,
        "HOURS" => 3_600_000,
        "DAYS" => 86_400_000,
        _ => return None,
    };
    interval.parse::<i64>().ok()?.checked_mul(unit)
}

/// A cron schedule's expression and zone; a period schedule has none.
pub(super) fn cron_of(schedule: &str) -> Option<(String, String)> {
    let (zone, expression) = schedule.strip_prefix("cron:")?.split_once(':')?;
    Some((expression.to_owned(), zone.to_owned()))
}
