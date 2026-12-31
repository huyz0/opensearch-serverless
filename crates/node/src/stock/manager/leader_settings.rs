//! The leader's settings while this node leads: read from the cluster
//! state the leader applies, the node's own settings under the persistent
//! cluster settings under the transient ones, as Java's
//! `ClusterSettings` merges them.
//!
//! A value Java would refuse cannot reach a stock cluster's state through
//! Java's settings API, but a Rust leader may follow one that was written
//! another way: such a value keeps the last good value (the default at
//! first) and is logged, rather than stopping the leader.

// The leader hand-over in `Stand` reads these; until it lands, only the
// tests do.
#![cfg_attr(not(test), allow(dead_code))]

use oss_stock_cluster_state::{ClusterState, Settings};
use oss_stock_coordination::{CoordinationSettings, Millis};
use oss_stock_leader::{LeaderSettings, Priority};

const PUBLISH_TIMEOUT: &str = "cluster.publish.timeout";
const AUTO_SHRINK: &str = "cluster.auto_shrink_voting_configuration";
const LAG_TIMEOUT: &str = "cluster.follower_lag.timeout";
const REROUTE_PRIORITY: &str = "cluster.routing.allocation.shard_state.reroute.priority";
const FOLLOWER_CHECK: [&str; 3] = [
    "cluster.fault_detection.follower_check.interval",
    "cluster.fault_detection.follower_check.timeout",
    "cluster.fault_detection.follower_check.retry_count",
];

/// The leader's settings in `state` over `node`'s, starting from `last`
/// (the settings read before, or the defaults).
pub(crate) fn read(node: &Settings, state: &ClusterState, last: &LeaderSettings) -> LeaderSettings {
    let meta = &state.metadata;
    let value = |key: &str| {
        meta.transient_settings
            .get(key)
            .or_else(|| meta.persistent_settings.get(key))
            .or_else(|| node.get(key))
    };
    let mut settings = *last;
    let defaults = LeaderSettings::default();
    settings.publish_timeout_ms = value(PUBLISH_TIMEOUT).map_or(defaults.publish_timeout_ms, |v| {
        kept(PUBLISH_TIMEOUT, v, time(v), last.publish_timeout_ms)
    });
    settings.lag_timeout_ms = value(LAG_TIMEOUT).map_or(defaults.lag_timeout_ms, |v| {
        kept(LAG_TIMEOUT, v, time(v), last.lag_timeout_ms)
    });
    settings.auto_shrink = value(AUTO_SHRINK).map_or(defaults.auto_shrink, |v| {
        kept(AUTO_SHRINK, v, boolean(v), last.auto_shrink)
    });
    settings.shard_state_reroute_priority =
        value(REROUTE_PRIORITY).map_or(defaults.shard_state_reroute_priority, |v| {
            kept(
                REROUTE_PRIORITY,
                v,
                priority(v),
                last.shard_state_reroute_priority,
            )
        });
    let mut check = defaults.follower_check;
    for key in FOLLOWER_CHECK {
        let Some(v) = value(key) else { continue };
        match CoordinationSettings::from_pairs([(key, v)]) {
            Ok(read) => check = with_key(check, key, read.follower_check),
            Err(error) => {
                warn(key, v, error.reason);
                check = with_key(check, key, last.follower_check);
            }
        }
    }
    settings.follower_check = check;
    settings
}

/// `check` with the field that `key` names taken from `from`.
fn with_key(
    mut check: oss_stock_coordination::CheckSettings,
    key: &str,
    from: oss_stock_coordination::CheckSettings,
) -> oss_stock_coordination::CheckSettings {
    if key == FOLLOWER_CHECK[0] {
        check.interval = from.interval;
    } else if key == FOLLOWER_CHECK[1] {
        check.timeout = from.timeout;
    } else {
        check.retry_count = from.retry_count;
    }
    check
}

/// The value read, or `last` with a warning when it does not parse.
fn kept<T>(key: &str, text: &str, read: Result<T, &'static str>, last: T) -> T {
    read.unwrap_or_else(|reason| {
        warn(key, text, reason);
        last
    })
}

fn warn(key: &str, value: &str, reason: &str) {
    oss_obs::warn!(
        "stock leader keeps a setting's last good value",
        key = key,
        value = value,
        reason = reason
    );
}

/// A positive time value (`Setting.timeSetting(key, default, 1ms)`).
fn time(text: &str) -> Result<Millis, &'static str> {
    // The publish timeout and the lag timeout share the follower check
    // timeout's parser and its minimum of 1 ms; neither has a maximum, so
    // a value past that timeout's is read through the interval's parser,
    // which has none and whose minimum it is already past.
    match CoordinationSettings::from_pairs([(FOLLOWER_CHECK[1], text)]) {
        Ok(read) => Ok(read.follower_check.timeout),
        Err(error) if error.reason == "above the setting's maximum" => Ok(
            CoordinationSettings::from_pairs([(FOLLOWER_CHECK[0], text)])
                .map_or(Millis::MAX, |read| read.follower_check.interval),
        ),
        Err(error) => Err(error.reason),
    }
}

/// `Booleans.parseBoolean`: only `true` and `false`.
fn boolean(text: &str) -> Result<bool, &'static str> {
    match text {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err("not true or false"),
    }
}

/// `Priority.valueOf(upper case)`, refusing all but the three Java's
/// `ShardStateAction` accepts.
fn priority(text: &str) -> Result<Priority, &'static str> {
    match text.to_ascii_uppercase().as_str() {
        "NORMAL" => Ok(Priority::Normal),
        "HIGH" => Ok(Priority::High),
        "URGENT" => Ok(Priority::Urgent),
        _ => Err("not NORMAL, HIGH or URGENT"),
    }
}

#[cfg(test)]
#[path = "leader_settings_tests.rs"]
mod tests;
