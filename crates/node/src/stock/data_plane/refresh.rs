//! How often a copy whose writer is elsewhere reads its shard's commit
//! again: stock's `index.refresh_interval`.

use std::time::Duration;

use super::super::catalog::Catalog;

/// How often a copy of index `uuid` whose writer is elsewhere reads the
/// shard's commit again: the index's `index.refresh_interval`, one second
/// when unset or unreadable, and at most [`FRESHEN_CEILING`], `-1` included.
pub(super) fn refresh_every(catalog: &Catalog, uuid: &str) -> Duration {
    let views = catalog.views();
    let set = views
        .by_uuid(uuid)
        .and_then(|view| view.settings.get(REFRESH_INTERVAL).map(str::to_owned));
    interval(set.as_deref())
}

/// The interval for a set `index.refresh_interval`, `None` when unset.
fn interval(set: Option<&str>) -> Duration {
    let every = match set {
        Some("-1") => FRESHEN_CEILING,
        Some(text) => time_value(text).unwrap_or(DEFAULT_REFRESH),
        None => DEFAULT_REFRESH,
    };
    every.min(FRESHEN_CEILING)
}

/// The longest a copy searches a commit it read before re-reading the
/// register, whatever the refresh interval. The node pack collector deletes
/// a pack only after two passes at least
/// [`SIGHTING_GAP_MILLIS`](oss_writer::pack::SIGHTING_GAP_MILLIS)
/// apart find no commit naming it, so a copy that read its commit within
/// half that gap before a search still has the bytes of that commit; a copy
/// kept on an older commit, as stock does at `-1`, could lose them.
pub(super) const FRESHEN_CEILING: Duration = Duration::from_secs(30);

/// Stock's refresh interval setting, and its default.
const REFRESH_INTERVAL: &str = "index.refresh_interval";
const DEFAULT_REFRESH: Duration = Duration::from_secs(1);

/// A stock time value (`TimeValue.parseTimeValue`) in any of its units:
/// `nanos`, `micros`, `ms`, `s`, `m`, `h` or `d`, or a bare `0`; `None` for
/// any other.
pub(crate) fn time_value(text: &str) -> Option<Duration> {
    let text = text.trim();
    if text == "0" {
        return Some(Duration::ZERO);
    }
    let (number, unit) = text.split_at(text.find(|c: char| !c.is_ascii_digit())?);
    let n: u64 = number.parse().ok()?;
    match unit {
        "nanos" => Some(Duration::from_nanos(n)),
        "micros" => Some(Duration::from_micros(n)),
        "ms" => Some(Duration::from_millis(n)),
        "s" => Some(Duration::from_secs(n)),
        "m" => n.checked_mul(60).map(Duration::from_secs),
        "h" => n.checked_mul(3_600).map(Duration::from_secs),
        "d" => n.checked_mul(86_400).map(Duration::from_secs),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{FRESHEN_CEILING, interval, time_value};

    #[test]
    fn a_refresh_interval_is_read_as_stock_writes_it() {
        assert_eq!(time_value("500ms"), Some(Duration::from_millis(500)));
        assert_eq!(time_value("1s"), Some(Duration::from_secs(1)));
        assert_eq!(time_value("2m"), Some(Duration::from_secs(120)));
        assert_eq!(time_value("1h"), Some(Duration::from_secs(3_600)));
        assert_eq!(time_value("2d"), Some(Duration::from_secs(172_800)));
        assert_eq!(time_value("500micros"), Some(Duration::from_micros(500)));
        assert_eq!(time_value("7nanos"), Some(Duration::from_nanos(7)));
        assert_eq!(time_value("0"), Some(Duration::ZERO));
        assert_eq!(time_value("1w"), None);
        assert_eq!(time_value("s"), None);
    }

    #[test]
    fn a_copy_reads_its_commit_at_least_every_ceiling_whatever_the_interval() {
        assert_eq!(interval(None), Duration::from_secs(1));
        assert_eq!(interval(Some("5s")), Duration::from_secs(5));
        assert_eq!(interval(Some("-1")), FRESHEN_CEILING);
        assert_eq!(interval(Some("30m")), FRESHEN_CEILING);
        assert!(
            FRESHEN_CEILING.as_millis() * 2 <= u128::from(oss_writer::pack::SIGHTING_GAP_MILLIS)
        );
    }
}
