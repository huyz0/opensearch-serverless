//! Who reclaims a deleted `hybrid` index and when: the designated member,
//! a delay after the tombstone (`docs/specs/stock-index-delete`, AC-2).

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
