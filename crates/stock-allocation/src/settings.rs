//! The settings allocation reads: time values, and the cluster settings
//! an allocation round sees.
//!
//! Ported from `libs/common/src/main/java/org/opensearch/common/unit/TimeValue.java`
//! (`parseTimeValue`), `RoutingAllocation`'s cluster settings and
//! `RemoteStoreNodeService.isMigratingToRemoteStore` at 3.10.0.

use oss_stock_cluster_state::metadata::Metadata;
use oss_stock_cluster_state::wire::settings::{SettingValue, Settings};

use crate::error::AllocationError;

/// `cluster.remote_store.compatibility_mode`.
pub const COMPATIBILITY_MODE: &str = "cluster.remote_store.compatibility_mode";
/// `cluster.migration.direction`.
pub const MIGRATION_DIRECTION: &str = "cluster.migration.direction";

/// `TimeValue.parseTimeValue(value).nanos()`, for the setting `key`.
///
/// # Errors
///
/// [`AllocationError::Setting`] with Java's message for a value with no
/// unit, a fraction, a negative other than -1 or no number.
pub fn time_nanos(key: &str, value: &str) -> Result<i64, AllocationError> {
    let normalized = value.to_lowercase();
    let normalized = normalized.trim();
    // Minutes are matched on the raw value: `M` would be months.
    let units: [(&str, i64, bool); 7] = [
        ("nanos", 1, false),
        ("micros", 1_000, false),
        ("ms", 1_000_000, false),
        ("s", 1_000_000_000, false),
        ("m", 60_000_000_000, true),
        ("h", 3_600_000_000_000, false),
        ("d", 86_400_000_000_000, false),
    ];
    for (suffix, nanos, raw) in units {
        let matches = if raw {
            value.ends_with(suffix)
        } else {
            normalized.ends_with(suffix)
        };
        if matches {
            let number = normalized.strip_suffix(suffix).unwrap_or(normalized).trim();
            return Ok(parse_count(key, value, number)?.saturating_mul(nanos));
        }
    }
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b == b'0');
    if let Some(rest) = normalized.strip_prefix('-')
        && rest
            .strip_suffix('1')
            .is_some_and(|z| z.is_empty() || digits(z))
    {
        return Ok(-1);
    }
    if digits(normalized) {
        return Ok(0);
    }
    Err(AllocationError::setting(
        key,
        format!(
            "failed to parse setting [{key}] with value [{value}] as a time value: unit is missing or unrecognized"
        ),
    ))
}

fn parse_count(key: &str, value: &str, number: &str) -> Result<i64, AllocationError> {
    match number.parse::<i64>() {
        Ok(n) if n < -1 => Err(AllocationError::setting(
            key,
            format!(
                "failed to parse setting [{key}] with value [{value}] as a time value: negative durations are not supported"
            ),
        )),
        Ok(n) => Ok(n),
        Err(_) if number.parse::<f64>().is_ok() => Err(AllocationError::setting(
            key,
            format!("failed to parse [{value}], fractional time values are not supported"),
        )),
        Err(_) => Err(AllocationError::setting(
            key,
            format!("failed to parse [{value}]"),
        )),
    }
}

/// `RoutingAllocation.clusterSettings`: the node's settings, overridden by
/// the persistent cluster settings, overridden by the transient ones
/// (`Metadata.settings`).
pub fn cluster_settings(node: &Settings, metadata: &Metadata) -> Settings {
    merge(
        node,
        &metadata.persistent_settings,
        &metadata.transient_settings,
    )
}

fn merge(node: &Settings, persistent: &Settings, transient: &Settings) -> Settings {
    let mut merged = node.clone();
    for layer in [persistent, transient] {
        for (key, value) in layer.0.iter() {
            merged.0.insert(key.clone(), value.clone());
        }
    }
    merged
}

/// `isMigratingToRemoteStore(metadata)`: mixed mode, migrating towards a
/// remote store.
pub fn migrating_to_remote_store(metadata: &Metadata) -> bool {
    migrating(&metadata.persistent_settings, &metadata.transient_settings)
}

fn migrating(persistent: &Settings, transient: &Settings) -> bool {
    let merged = merge(&Settings::default(), persistent, transient);
    let is = |key: &str, want: &str| matches!(merged.0.get(key), Some(SettingValue::String(v)) if v.eq_ignore_ascii_case(want));
    is(COMPATIBILITY_MODE, "mixed") && is(MIGRATION_DIRECTION, "remote_store")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nanos(v: &str) -> Result<i64, AllocationError> {
        time_nanos("k", v)
    }

    #[test]
    fn units_read_as_java_reads_them() {
        assert_eq!(nanos("7nanos").ok(), Some(7));
        assert_eq!(nanos("3micros").ok(), Some(3_000));
        assert_eq!(nanos("5ms").ok(), Some(5_000_000));
        assert_eq!(nanos("2s").ok(), Some(2_000_000_000));
        assert_eq!(nanos(" 2 S ").ok(), Some(2_000_000_000));
        assert_eq!(nanos("1m").ok(), Some(60_000_000_000));
        assert_eq!(nanos("1h").ok(), Some(3_600_000_000_000));
        assert_eq!(nanos("1d").ok(), Some(86_400_000_000_000));
        assert_eq!(nanos("0").ok(), Some(0));
        assert_eq!(nanos("000").ok(), Some(0));
        assert_eq!(nanos("-1").ok(), Some(-1));
        assert_eq!(nanos("-001").ok(), Some(-1));
        assert_eq!(nanos("-1s").ok(), Some(-1_000_000_000));
    }

    #[test]
    fn bad_values_are_refused_with_java_words() {
        let text = |v: &str| nanos(v).err().map(|e| e.to_string()).unwrap_or_default();
        assert!(text("5").contains("unit is missing or unrecognized"));
        assert!(text("1M").contains("unit is missing or unrecognized"));
        assert!(text("1.5s").contains("fractional time values are not supported"));
        assert!(text("-2s").contains("negative durations are not supported"));
        assert!(text("xs").ends_with("failed to parse [xs]"));
    }

    #[test]
    fn transient_settings_win_over_persistent_over_node() {
        let set = |pairs: &[(&str, &str)]| {
            let mut s = Settings::default();
            for (k, v) in pairs {
                s.0.insert((*k).to_owned(), SettingValue::String((*v).to_owned()));
            }
            s
        };
        let (persistent, transient) = (set(&[("a", "p"), ("b", "p")]), set(&[("b", "t")]));
        let merged = merge(&set(&[("a", "n"), ("c", "n")]), &persistent, &transient);
        assert_eq!(merged.get("a"), Some("p"));
        assert_eq!(merged.get("b"), Some("t"));
        assert_eq!(merged.get("c"), Some("n"));
        assert!(!migrating(&persistent, &transient));
        let mixed = set(&[
            (COMPATIBILITY_MODE, "MIXED"),
            (MIGRATION_DIRECTION, "remote_store"),
        ]);
        assert!(migrating(&mixed, &Settings::default()));
        assert!(!migrating(&mixed, &set(&[(MIGRATION_DIRECTION, "none")])));
    }
}
