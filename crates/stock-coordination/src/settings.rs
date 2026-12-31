//! The stock settings the follower reads, with the Java's defaults and
//! bounds (`PeerFinder`, `LeaderChecker`, `FollowersChecker`).
//!
//! They are stock node settings, read as a stock node reads them, so a Rust
//! node in a stock cluster is configured like its Java peers. The follower
//! checks are the cluster manager's, not this node's: they are parsed here
//! so the simulation's scripted manager detects a lost follower as a Java
//! manager configured the same way would.

use std::fmt;

/// Milliseconds, the follower's unit of time.
pub type Millis = u64;

/// One fault-detection check's settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckSettings {
    /// Time between the end of one check and the start of the next.
    pub interval: Millis,
    /// How long one check waits for its answer.
    pub timeout: Millis,
    /// Consecutive failed checks before the checked node is failed.
    pub retry_count: u32,
}

/// Every setting the follower and its checks read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoordinationSettings {
    /// `discovery.find_peers_interval`: 1 s, at least 1 ms.
    pub find_peers_interval: Millis,
    /// `discovery.request_peers_timeout`: 3 s, at least 1 ms.
    pub request_peers_timeout: Millis,
    /// `cluster.fault_detection.leader_check.*`: 1 s (at least 100 ms),
    /// 10 s (1 ms to 60 s), 3 (at least 1).
    pub leader_check: CheckSettings,
    /// `cluster.fault_detection.follower_check.*`: 1 s (at least 100 ms),
    /// 10 s (1 ms to 150 s), 3 (at least 1).
    pub follower_check: CheckSettings,
}

impl Default for CoordinationSettings {
    fn default() -> Self {
        let check = CheckSettings {
            interval: 1_000,
            timeout: 10_000,
            retry_count: 3,
        };
        Self {
            find_peers_interval: 1_000,
            request_peers_timeout: 3_000,
            leader_check: check,
            follower_check: check,
        }
    }
}

/// A setting value the Java would refuse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingError {
    /// The key.
    pub key: &'static str,
    /// Why.
    pub reason: &'static str,
}

impl fmt::Display for SettingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "failed to parse setting [{}]: {}", self.key, self.reason)
    }
}

impl std::error::Error for SettingError {}

/// A time setting: its key and bounds.
struct TimeKey {
    key: &'static str,
    min: Millis,
    max: Millis,
}

const FIND_PEERS_INTERVAL: TimeKey = TimeKey {
    key: "discovery.find_peers_interval",
    min: 1,
    max: Millis::MAX,
};
const REQUEST_PEERS_TIMEOUT: TimeKey = TimeKey {
    key: "discovery.request_peers_timeout",
    min: 1,
    max: Millis::MAX,
};
const LEADER_INTERVAL: TimeKey = TimeKey {
    key: "cluster.fault_detection.leader_check.interval",
    min: 100,
    max: Millis::MAX,
};
const LEADER_TIMEOUT: TimeKey = TimeKey {
    key: "cluster.fault_detection.leader_check.timeout",
    min: 1,
    max: 60_000,
};
const LEADER_RETRY: &str = "cluster.fault_detection.leader_check.retry_count";
const FOLLOWER_INTERVAL: TimeKey = TimeKey {
    key: "cluster.fault_detection.follower_check.interval",
    min: 100,
    max: Millis::MAX,
};
const FOLLOWER_TIMEOUT: TimeKey = TimeKey {
    key: "cluster.fault_detection.follower_check.timeout",
    min: 1,
    max: 150_000,
};
const FOLLOWER_RETRY: &str = "cluster.fault_detection.follower_check.retry_count";

impl CoordinationSettings {
    /// The settings in `pairs` (flat keys, string values), defaults for the
    /// rest. Keys this module does not read are ignored: they are the
    /// node's other settings.
    ///
    /// # Errors
    ///
    /// [`SettingError`] for a value the Java refuses: not a time value or
    /// a whole number, or outside the setting's bounds.
    pub fn from_pairs<'a>(
        pairs: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<Self, SettingError> {
        let mut settings = Self::default();
        for (key, value) in pairs {
            match key {
                k if k == FIND_PEERS_INTERVAL.key => {
                    settings.find_peers_interval = time(&FIND_PEERS_INTERVAL, value)?;
                }
                k if k == REQUEST_PEERS_TIMEOUT.key => {
                    settings.request_peers_timeout = time(&REQUEST_PEERS_TIMEOUT, value)?;
                }
                k if k == LEADER_INTERVAL.key => {
                    settings.leader_check.interval = time(&LEADER_INTERVAL, value)?;
                }
                k if k == LEADER_TIMEOUT.key => {
                    settings.leader_check.timeout = time(&LEADER_TIMEOUT, value)?;
                }
                LEADER_RETRY => settings.leader_check.retry_count = count(LEADER_RETRY, value)?,
                k if k == FOLLOWER_INTERVAL.key => {
                    settings.follower_check.interval = time(&FOLLOWER_INTERVAL, value)?;
                }
                k if k == FOLLOWER_TIMEOUT.key => {
                    settings.follower_check.timeout = time(&FOLLOWER_TIMEOUT, value)?;
                }
                FOLLOWER_RETRY => {
                    settings.follower_check.retry_count = count(FOLLOWER_RETRY, value)?;
                }
                _ => {}
            }
        }
        Ok(settings)
    }
}

/// `Setting.timeSetting`'s parse and bounds check.
fn time(key: &TimeKey, value: &str) -> Result<Millis, SettingError> {
    let millis = parse_time(value).map_err(|reason| SettingError {
        key: key.key,
        reason,
    })?;
    if millis < key.min {
        return Err(SettingError {
            key: key.key,
            reason: "below the setting's minimum",
        });
    }
    if millis > key.max {
        return Err(SettingError {
            key: key.key,
            reason: "above the setting's maximum",
        });
    }
    Ok(millis)
}

/// `Setting.intSetting(key, 3, 1)`.
fn count(key: &'static str, value: &str) -> Result<u32, SettingError> {
    let parsed: i64 = value.parse().map_err(|_| SettingError {
        key,
        reason: "not a whole number",
    })?;
    if parsed < 1 {
        return Err(SettingError {
            key,
            reason: "below the setting's minimum of 1",
        });
    }
    u32::try_from(parsed).map_err(|_| SettingError {
        key,
        reason: "above the largest int",
    })
}

/// `TimeValue.parseTimeValue`, in whole milliseconds (a sub-millisecond
/// remainder is dropped). `-1` is refused, since every setting here has a
/// positive minimum.
///
/// # Errors
///
/// Why the text is not a time value.
pub fn parse_time(value: &str) -> Result<Millis, &'static str> {
    let value = value.trim().to_ascii_lowercase();
    if value == "0" {
        return Ok(0);
    }
    // Longest suffixes first, so `ms` is not read as `s`.
    const UNITS: [(&str, u64, u64); 7] = [
        ("nanos", 1, 1_000_000),
        ("micros", 1, 1_000),
        ("ms", 1, 1),
        ("s", 1_000, 1),
        ("m", 60_000, 1),
        ("h", 3_600_000, 1),
        ("d", 86_400_000, 1),
    ];
    for (suffix, multiply, divide) in UNITS {
        if let Some(number) = value.strip_suffix(suffix) {
            let number: u64 = number.trim().parse().map_err(|_| {
                if number.contains('.') {
                    "fractional time values are not supported"
                } else {
                    "not a time value"
                }
            })?;
            return number
                .checked_mul(multiply)
                .and_then(|n| n.checked_div(divide))
                .ok_or("a time value too large");
        }
    }
    Err("a time value needs a unit")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_defaults_hold_without_settings() {
        let settings = CoordinationSettings::from_pairs([]).unwrap();
        assert_eq!(settings, CoordinationSettings::default());
        assert_eq!(settings.leader_check.interval, 1_000);
        assert_eq!(settings.leader_check.timeout, 10_000);
        assert_eq!(settings.follower_check.retry_count, 3);
        assert_eq!(settings.request_peers_timeout, 3_000);
    }

    #[test]
    fn every_key_is_read_with_its_units() {
        let settings = CoordinationSettings::from_pairs([
            ("discovery.find_peers_interval", "250ms"),
            ("discovery.request_peers_timeout", "2s"),
            ("cluster.fault_detection.leader_check.interval", "2s"),
            ("cluster.fault_detection.leader_check.timeout", "1m"),
            ("cluster.fault_detection.leader_check.retry_count", "5"),
            ("cluster.fault_detection.follower_check.interval", "500ms"),
            ("cluster.fault_detection.follower_check.timeout", "150s"),
            ("cluster.fault_detection.follower_check.retry_count", "2"),
            ("node.name", "r1"),
        ])
        .unwrap();
        assert_eq!(settings.find_peers_interval, 250);
        assert_eq!(settings.request_peers_timeout, 2_000);
        assert_eq!(
            settings.leader_check,
            CheckSettings {
                interval: 2_000,
                timeout: 60_000,
                retry_count: 5
            }
        );
        assert_eq!(
            settings.follower_check,
            CheckSettings {
                interval: 500,
                timeout: 150_000,
                retry_count: 2
            }
        );
    }

    #[test]
    fn values_at_the_java_bounds_are_accepted() {
        let settings = CoordinationSettings::from_pairs([
            ("cluster.fault_detection.leader_check.interval", "100ms"),
            ("cluster.fault_detection.leader_check.timeout", "60s"),
            ("cluster.fault_detection.follower_check.timeout", "1ms"),
            ("cluster.fault_detection.follower_check.retry_count", "1"),
        ])
        .unwrap();
        assert_eq!(settings.leader_check.interval, 100);
        assert_eq!(settings.leader_check.timeout, 60_000);
        assert_eq!(settings.follower_check.timeout, 1);
        assert_eq!(settings.follower_check.retry_count, 1);
    }

    #[test]
    fn time_values_parse_as_the_java_does() {
        assert_eq!(parse_time("0"), Ok(0));
        assert_eq!(parse_time(" 3S "), Ok(3_000));
        assert_eq!(parse_time("2h"), Ok(7_200_000));
        assert_eq!(parse_time("1d"), Ok(86_400_000));
        assert_eq!(parse_time("1500micros"), Ok(1));
        assert_eq!(parse_time("2000000nanos"), Ok(2));
        assert!(parse_time("1.5s").unwrap_err().contains("fractional"));
        assert_eq!(parse_time("10"), Err("a time value needs a unit"));
        assert_eq!(parse_time("xs"), Err("not a time value"));
        assert_eq!(parse_time("-1"), Err("a time value needs a unit"));
        assert_eq!(
            parse_time("99999999999999999d"),
            Err("a time value too large")
        );
    }

    #[test]
    fn values_outside_the_java_bounds_are_refused() {
        let refused = |key: &'static str, value: &'static str| {
            CoordinationSettings::from_pairs([(key, value)]).unwrap_err()
        };
        let low = refused("cluster.fault_detection.leader_check.interval", "99ms");
        assert_eq!(low.reason, "below the setting's minimum");
        assert!(low.to_string().contains("leader_check.interval"));
        assert_eq!(
            refused("cluster.fault_detection.leader_check.timeout", "61s").reason,
            "above the setting's maximum"
        );
        assert_eq!(
            refused("cluster.fault_detection.follower_check.timeout", "151s").reason,
            "above the setting's maximum"
        );
        assert_eq!(
            refused("cluster.fault_detection.follower_check.interval", "0").reason,
            "below the setting's minimum"
        );
        assert_eq!(
            refused("discovery.find_peers_interval", "0").reason,
            "below the setting's minimum"
        );
        assert_eq!(
            refused("discovery.request_peers_timeout", "1.5s").key,
            "discovery.request_peers_timeout"
        );
        assert_eq!(
            refused("cluster.fault_detection.leader_check.retry_count", "0").reason,
            "below the setting's minimum of 1"
        );
        // `Integer.parseInt` does not trim.
        assert_eq!(
            refused("cluster.fault_detection.follower_check.retry_count", " 3").reason,
            "not a whole number"
        );
        assert_eq!(
            refused("cluster.fault_detection.follower_check.retry_count", "x").reason,
            "not a whole number"
        );
        assert_eq!(
            refused(
                "cluster.fault_detection.follower_check.retry_count",
                "4294967296"
            )
            .reason,
            "above the largest int"
        );
    }
}
