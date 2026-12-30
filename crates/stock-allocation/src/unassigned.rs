//! Why a copy is unassigned, and the delayed allocation of copies whose
//! node left.
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/routing/UnassignedInfo.java`
//! at 3.10.0: the reasons and statuses, `failedShard`, the node-left
//! timeout from index and cluster settings, `getRemainingDelay`,
//! `findNextDelayedAllocation` and `getNumberOfDelayedUnassigned`.

use oss_stock_cluster_state::map::Set;
use oss_stock_cluster_state::routing::shard::{RawException, UnassignedInfo};
use oss_stock_cluster_state::wire::settings::Settings;

use crate::copy::Copy;
use crate::error::AllocationError;
use crate::settings::time_nanos;

/// `UnassignedInfo.Reason` ordinals.
pub mod reason {
    /// `INDEX_CREATED`.
    pub const INDEX_CREATED: u8 = 0;
    /// `CLUSTER_RECOVERED`.
    pub const CLUSTER_RECOVERED: u8 = 1;
    /// `REPLICA_ADDED`.
    pub const REPLICA_ADDED: u8 = 6;
    /// `ALLOCATION_FAILED`.
    pub const ALLOCATION_FAILED: u8 = 7;
    /// `NODE_LEFT`.
    pub const NODE_LEFT: u8 = 8;
    /// `REROUTE_CANCELLED`.
    pub const REROUTE_CANCELLED: u8 = 9;
    /// `REINITIALIZED`.
    pub const REINITIALIZED: u8 = 10;
    /// `REALLOCATED_REPLICA`.
    pub const REALLOCATED_REPLICA: u8 = 11;
    /// `PRIMARY_FAILED`.
    pub const PRIMARY_FAILED: u8 = 12;
    /// `MANUAL_ALLOCATION`.
    pub const MANUAL_ALLOCATION: u8 = 14;
}

/// `UnassignedInfo.AllocationStatus` ids.
pub mod status {
    /// `DECIDERS_NO`.
    pub const DECIDERS_NO: u8 = 0;
    /// `NO_VALID_SHARD_COPY`.
    pub const NO_VALID_SHARD_COPY: u8 = 1;
    /// `DECIDERS_THROTTLED`.
    pub const DECIDERS_THROTTLED: u8 = 2;
    /// `FETCHING_SHARD_DATA`.
    pub const FETCHING_SHARD_DATA: u8 = 3;
    /// `DELAYED_ALLOCATION`.
    pub const DELAYED_ALLOCATION: u8 = 4;
    /// `NO_ATTEMPT`.
    pub const NO_ATTEMPT: u8 = 5;
}

/// `index.unassigned.node_left.delayed_timeout`.
pub const INDEX_NODE_LEFT_TIMEOUT: &str = "index.unassigned.node_left.delayed_timeout";
/// `cluster.routing.allocation.unassigned.node_left.delayed_timeout`.
pub const CLUSTER_NODE_LEFT_TIMEOUT: &str =
    "cluster.routing.allocation.unassigned.node_left.delayed_timeout";
/// `DEFAULT_DELAYED_NODE_LEFT_TIMEOUT`: one minute.
pub const DEFAULT_NODE_LEFT_TIMEOUT_NANOS: i64 = 60_000_000_000;

/// An unassigned info with no failure, attempt or failed node
/// (`new UnassignedInfo(reason, message, null, 0, ...)`).
pub fn plain(reason: u8, message: String, millis: i64, delayed: bool) -> UnassignedInfo {
    UnassignedInfo {
        reason,
        unassigned_time_millis: millis,
        delayed,
        message: Some(message),
        failure: None,
        failed_allocations: 0,
        last_allocation_status: status::NO_ATTEMPT,
        failed_node_ids: Set::default(),
    }
}

/// `new UnassignedInfo(reason, null)`: no message either.
pub fn plain_without_message(reason: u8, millis: i64) -> UnassignedInfo {
    UnassignedInfo {
        message: None,
        ..plain(reason, String::new(), millis, false)
    }
}

/// `UnassignedInfo.failedShard`: one more failed allocation, on the copy's
/// node. The failed nodes accumulate only once the copy already carried an
/// unassigned info.
pub fn failed_shard(
    copy: &Copy,
    message: &str,
    failure: Option<RawException>,
    millis: i64,
) -> UnassignedInfo {
    let node = copy.node().unwrap_or_default();
    let previous = copy.unassigned_info();
    let failed_allocations = previous.map_or(0, |p| p.failed_allocations);
    let failed_node_ids = match previous {
        None => Set::default(),
        Some(p) => {
            let mut ids: Vec<String> = p.failed_node_ids.as_slice().to_vec();
            if !ids.iter().any(|id| id == node) {
                // ALLOC: one node id more than the copy already carried.
                ids.push(node.to_owned());
            }
            Set::from_vec(ids)
        }
    };
    UnassignedInfo {
        reason: reason::ALLOCATION_FAILED,
        unassigned_time_millis: millis,
        delayed: false,
        message: Some(format!("failed shard on node [{node}]: {message}")),
        failure,
        failed_allocations: failed_allocations.saturating_add(1),
        last_allocation_status: status::NO_ATTEMPT,
        failed_node_ids,
    }
}

/// `getNodeLeftDelayedTimeout` in nanos: the index's own timeout when it
/// sets one, else the cluster's, else a minute.
///
/// # Errors
///
/// [`AllocationError::Setting`] for a value that is not a non-negative time.
pub fn node_left_timeout_nanos(
    index: &Settings,
    cluster: &Settings,
) -> Result<i64, AllocationError> {
    // A key set to null exists but reads as the default, as Java's `Setting.get`.
    if index.0.contains_key(INDEX_NODE_LEFT_TIMEOUT) {
        return index
            .get(INDEX_NODE_LEFT_TIMEOUT)
            .map_or(Ok(DEFAULT_NODE_LEFT_TIMEOUT_NANOS), |v| {
                positive(INDEX_NODE_LEFT_TIMEOUT, v)
            });
    }
    cluster
        .get(CLUSTER_NODE_LEFT_TIMEOUT)
        .map_or(Ok(DEFAULT_NODE_LEFT_TIMEOUT_NANOS), |v| {
            positive(CLUSTER_NODE_LEFT_TIMEOUT, v)
        })
}

/// `Setting.positiveTimeSetting`'s parse.
fn positive(key: &str, value: &str) -> Result<i64, AllocationError> {
    let nanos = time_nanos(key, value)?;
    if nanos < 0 {
        return Err(AllocationError::setting(
            key,
            format!("failed to parse value [{value}] for setting [{key}], must be >= [0ms]"),
        ));
    }
    Ok(nanos)
}

/// `getRemainingDelay`: what is left of `timeout` since `since`, at `now`,
/// never below zero.
pub fn remaining_delay(now: i64, since: i64, timeout: i64) -> i64 {
    timeout
        .saturating_sub(now.saturating_sub(since).max(0))
        .max(0)
}

#[cfg(test)]
#[path = "unassigned_tests.rs"]
mod tests;
