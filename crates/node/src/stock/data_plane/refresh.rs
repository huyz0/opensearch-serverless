//! How often a copy whose writer is elsewhere reads its shard's commit
//! again: stock's `index.refresh_interval`.

use std::time::Duration;

use super::super::catalog::Catalog;

/// How often a copy of index `uuid` whose writer is elsewhere reads the
/// shard's commit again: the index's `index.refresh_interval`, one second
/// when unset or unreadable; never at `-1`, as stock.
pub(super) fn refresh_every(catalog: &Catalog, uuid: &str) -> Option<Duration> {
    let views = catalog.views();
    let set = views
        .by_uuid(uuid)
        .and_then(|view| view.settings.get(REFRESH_INTERVAL).map(str::to_owned));
    match set.as_deref() {
        Some("-1") => None,
        Some(text) => Some(time_value(text).unwrap_or(DEFAULT_REFRESH)),
        None => Some(DEFAULT_REFRESH),
    }
}

/// Stock's refresh interval setting, and its default.
const REFRESH_INTERVAL: &str = "index.refresh_interval";
const DEFAULT_REFRESH: Duration = Duration::from_secs(1);

/// A stock time value of milliseconds, seconds or minutes (`500ms`, `1s`,
/// `2m`); `None` for any other.
pub(super) fn time_value(text: &str) -> Option<Duration> {
    let (number, unit) = text.split_at(text.find(|c: char| !c.is_ascii_digit())?);
    let n: u64 = number.parse().ok()?;
    match unit {
        "ms" => Some(Duration::from_millis(n)),
        "s" => Some(Duration::from_secs(n)),
        "m" => n.checked_mul(60).map(Duration::from_secs),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::time_value;

    #[test]
    fn a_refresh_interval_is_read_as_stock_writes_it() {
        assert_eq!(time_value("500ms"), Some(Duration::from_millis(500)));
        assert_eq!(time_value("1s"), Some(Duration::from_secs(1)));
        assert_eq!(time_value("2m"), Some(Duration::from_secs(120)));
        assert_eq!(time_value("1h"), None);
        assert_eq!(time_value("s"), None);
    }
}
