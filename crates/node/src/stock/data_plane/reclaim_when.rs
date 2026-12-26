//! Who reclaims a deleted `hybrid` index and when: the designated member,
//! a delay after the tombstone, and how long a failed drain waits
//! (`docs/specs/stock-index-delete`, AC-2).

use oss_stock_cluster_state::ClusterState;

use super::super::placement::STORAGE_PREFIX;

/// A stock follower's lag timeout and the manager's publication timeout,
/// with Java's defaults: a member that missed the delete stops writing
/// within their sum.
const FOLLOWER_LAG: (&str, i64) = ("cluster.follower_lag.timeout", 90_000);
const PUBLISH: (&str, i64) = ("cluster.publish.timeout", 30_000);
/// Slack on top, for clocks and a publish pass already under way.
const MARGIN_MILLIS: i64 = 60_000;
/// Whether member `local` files and drains: the lowest node id among the
/// state's members (nodes announcing a storage attribute).
pub(crate) fn designated(state: &ClusterState, local: &str) -> bool {
    state
        .nodes
        .nodes
        .iter()
        .map(|(_, n)| n)
        .filter(|n| {
            n.attributes
                .iter()
                .any(|(key, _)| key.starts_with(STORAGE_PREFIX))
        })
        .map(|n| n.id.as_str())
        .min()
        == Some(local)
}

/// How long after a delete its storage is reclaimed: the follower lag and
/// publication timeouts `state` sets (persistent, then transient), a lease
/// lifetime and a margin.
pub(crate) fn delay_millis(state: &ClusterState, ttl_millis: i64) -> i64 {
    let setting = |(key, default): (&str, i64)| {
        let meta = &state.metadata;
        meta.transient_settings
            .get(key)
            .or_else(|| meta.persistent_settings.get(key))
            .and_then(super::refresh::time_value)
            .and_then(|d| i64::try_from(d.as_millis()).ok())
            .unwrap_or(default)
    };
    setting(FOLLOWER_LAG)
        .saturating_add(setting(PUBLISH))
        .saturating_add(ttl_millis.max(0))
        .saturating_add(MARGIN_MILLIS)
}

/// How long a drain that failed waits before it lists again, doubled for
/// each failure in a row up to [`RETRY_MOST_MILLIS`].
pub(crate) const RETRY_MILLIS: i64 = 60_000;
/// The longest wait after failed drains: six hours.
pub(crate) const RETRY_MOST_MILLIS: i64 = 6 * 60 * 60 * 1000;

/// What a drain found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Drained {
    /// Every due intent reclaimed; when the next falls due.
    Next(super::reclaim::Next),
    /// One failed; the next known due time, if any.
    Failed(Option<i64>),
}

/// The wait after `failures` drains in a row failed before this one.
pub(crate) fn retry_millis(failures: u32) -> i64 {
    RETRY_MILLIS
        .saturating_mul(1i64 << failures.min(20))
        .min(RETRY_MOST_MILLIS)
}

/// The earlier of `at`, if any, and `due`.
pub(crate) fn earliest(at: Option<i64>, due: i64) -> i64 {
    at.map_or(due, |at| at.min(due))
}
