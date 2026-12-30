//! Java's printed forms of a copy and its unassigned info, as decider
//! explanations quote them.
//!
//! Ported from `ShardRouting.shortSummary`, `AllocationId.toString`,
//! `UnassignedInfo.shortSummary` and the `toString` of each
//! `RecoverySource` at 3.10.0.

use std::fmt::Write as _;

use oss_stock_cluster_state::routing::recovery::RecoverySource;
use oss_stock_cluster_state::routing::shard::{ShardRouting, UnassignedInfo};

use crate::copy::Copy;

/// `UnassignedInfo.Reason` names by ordinal.
const REASONS: [&str; 17] = [
    "INDEX_CREATED",
    "CLUSTER_RECOVERED",
    "INDEX_REOPENED",
    "DANGLING_INDEX_IMPORTED",
    "NEW_INDEX_RESTORED",
    "EXISTING_INDEX_RESTORED",
    "REPLICA_ADDED",
    "ALLOCATION_FAILED",
    "NODE_LEFT",
    "REROUTE_CANCELLED",
    "REINITIALIZED",
    "REALLOCATED_REPLICA",
    "PRIMARY_FAILED",
    "FORCED_EMPTY_PRIMARY",
    "MANUAL_ALLOCATION",
    "INDEX_CLOSED",
    "NODE_RESTARTING",
];

/// `AllocationStatus.value()` by id.
const STATUSES: [&str; 6] = [
    "deciders_no",
    "no_valid_shard_copy",
    "deciders_throttled",
    "fetching_shard_data",
    "delayed_allocation",
    "no_attempt",
];

/// `ShardRoutingState` names by id.
fn state_name(state: u8) -> &'static str {
    match state {
        1 => "UNASSIGNED",
        2 => "INITIALIZING",
        3 => "STARTED",
        4 => "RELOCATING",
        _ => "UNKNOWN",
    }
}

/// `ShardRouting.toString()` of `copy`.
pub(crate) fn copy_summary(copy: &Copy) -> String {
    let r: &ShardRouting = &copy.routing;
    let mut s = String::new();
    // Writing to a String cannot fail.
    let _ = write!(
        s,
        "[{}][{}], node[{}], ",
        copy.shard.index.name,
        copy.shard.id,
        r.current_node_id.as_deref().unwrap_or("null")
    );
    if let Some(to) = &r.relocating_node_id {
        let _ = write!(s, "relocating [{to}], ");
    }
    s.push_str(if r.primary {
        "[P]"
    } else if r.search_only {
        "[S]"
    } else {
        "[R]"
    });
    if let Some(source) = &r.recovery_source {
        let _ = write!(s, ", recovery_source[{}]", recovery(source));
    }
    let _ = write!(s, ", s[{}]", state_name(r.state));
    if let Some(a) = &r.allocation_id {
        let _ = write!(s, ", a[id={}", a.id);
        if let Some(rid) = &a.relocation_id {
            let _ = write!(s, ", rId={rid}");
        }
        s.push(']');
    }
    if let Some(info) = &r.unassigned_info {
        let _ = write!(s, ", {}", info_summary(info));
    }
    if let Some(size) = r.expected_shard_size.filter(|n| *n != -1) {
        let _ = write!(s, ", expected_shard_size[{size}]");
    }
    s
}

/// `RecoverySource.toString()`.
fn recovery(source: &RecoverySource) -> String {
    match source {
        RecoverySource::EmptyStore => "new shard recovery".to_owned(),
        RecoverySource::ExistingStore {
            bootstrap_new_history_uuid,
        } => {
            format!("existing store recovery; bootstrap_history_uuid={bootstrap_new_history_uuid}")
        }
        RecoverySource::Peer => "peer recovery".to_owned(),
        RecoverySource::Snapshot(s) => format!(
            "snapshot recovery [{}] from {}:{}/{}",
            s.restore_uuid, s.repository, s.snapshot_name, s.snapshot_uuid
        ),
        RecoverySource::LocalShards => "local shards recovery".to_owned(),
        RecoverySource::RemoteStore { restore_uuid, .. } => {
            format!("remote store recovery [{restore_uuid}]")
        }
        RecoverySource::InPlaceSplitShard => "in-place shard split".to_owned(),
    }
}

/// `UnassignedInfo.toString()`. A failure prints its class and message,
/// not Java's nested detail.
pub(crate) fn info_summary(info: &UnassignedInfo) -> String {
    let mut s = String::from("unassigned_info[");
    let reason = REASONS
        .get(usize::from(info.reason))
        .copied()
        .unwrap_or("UNKNOWN");
    let _ = write!(
        s,
        "[reason={reason}], at[{}]",
        utc_millis(info.unassigned_time_millis)
    );
    if info.failed_allocations > 0 {
        let _ = write!(s, ", failed_attempts[{}]", info.failed_allocations);
    }
    let failed: Vec<&String> = info.failed_node_ids.as_slice().iter().collect();
    if !failed.is_empty() {
        let names: Vec<&str> = failed.iter().map(|n| n.as_str()).collect();
        let _ = write!(s, ", failed_nodes[[{}]]", names.join(", "));
    }
    let _ = write!(s, ", delayed={}", info.delayed);
    if let Some(message) = &info.message {
        let _ = write!(s, ", details[{message}");
        if let Some(failure) = &info.failure {
            let _ = write!(
                s,
                ", failure [{}]",
                failure.summary.message.as_deref().unwrap_or("null")
            );
        }
        s.push(']');
    }
    let status = STATUSES
        .get(usize::from(info.last_allocation_status))
        .copied()
        .unwrap_or("unknown");
    let _ = write!(s, ", allocation_status[{status}]]");
    s
}

/// `date_optional_time` in UTC: `yyyy-MM-ddTHH:mm:ss.SSSZ`.
// ARITH: every value is a remainder or a quotient of an i64 millis count
// by a constant, far inside i64 for any representable date.
#[allow(clippy::arithmetic_side_effects)]
pub(crate) fn utc_millis(millis: i64) -> String {
    let days = millis.div_euclid(86_400_000);
    let of_day = millis.rem_euclid(86_400_000);
    // Civil date from days since 1970-01-01 (Howard Hinnant's method).
    let z = days.saturating_add(719_468);
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        of_day / 3_600_000,
        of_day / 60_000 % 60,
        of_day / 1000 % 60,
        of_day % 1000
    )
}

#[cfg(test)]
mod tests {
    use oss_stock_cluster_state::routing::recovery::{IndexId, SnapshotSource};
    use oss_stock_cluster_state::routing::shard::RawException;

    use super::*;
    use crate::testkit::{decided, shard};

    #[test]
    fn every_recovery_source_prints_as_java_does() {
        let index = IndexId {
            name: "i".into(),
            id: "x".into(),
            shard_path_type: 0,
        };
        let snapshot = SnapshotSource {
            restore_uuid: "r".into(),
            repository: "repo".into(),
            snapshot_name: "snap".into(),
            snapshot_uuid: "u".into(),
            version: 0,
            index: index.clone(),
            searchable: false,
            remote_store_shallow_copy: false,
            source_remote_store_repository: None,
            source_remote_translog_repository: None,
            pinned_timestamp: 0,
        };
        let printed: Vec<String> = [
            RecoverySource::EmptyStore,
            RecoverySource::ExistingStore {
                bootstrap_new_history_uuid: true,
            },
            RecoverySource::Peer,
            RecoverySource::Snapshot(Box::new(snapshot)),
            RecoverySource::LocalShards,
            RecoverySource::RemoteStore {
                restore_uuid: "q".into(),
                version: 0,
                index,
            },
            RecoverySource::InPlaceSplitShard,
        ]
        .iter()
        .map(recovery)
        .collect();
        assert_eq!(
            printed,
            [
                "new shard recovery",
                "existing store recovery; bootstrap_history_uuid=true",
                "peer recovery",
                "snapshot recovery [r] from repo:snap/u",
                "local shards recovery",
                "remote store recovery [q]",
                "in-place shard split",
            ]
        );
    }

    #[test]
    fn a_search_copy_with_failures_prints_every_part() {
        let state = decided("max_retry");
        let routing = state
            .routing_table
            .indices
            .get("i")
            .unwrap()
            .shards
            .get(&0)
            .unwrap()
            .shards[1]
            .clone();
        let mut copy = Copy {
            shard: shard(&state, "i", 0),
            routing,
            unassigned_nanos: 0,
        };
        copy.routing.search_only = true;
        copy.routing.primary = false;
        let info = copy.routing.unassigned_info.as_mut().unwrap();
        info.failed_node_ids =
            oss_stock_cluster_state::Set::from_vec(vec!["n1".into(), "n2".into()]);
        info.failure = Some(RawException {
            bytes: Vec::new(),
            summary: Default::default(),
        });
        info.reason = 99;
        info.last_allocation_status = 99;
        let printed = copy_summary(&copy);
        assert!(
            printed.starts_with(
                "[i][0], node[null], [S], recovery_source[peer recovery], s[UNASSIGNED]"
            ),
            "{printed}"
        );
        assert!(
            printed.contains("[reason=UNKNOWN]") && printed.contains("failed_nodes[[n1, n2]]"),
            "{printed}"
        );
        assert!(
            printed.contains("details[failed to start, failure [null]]")
                && printed.ends_with("allocation_status[unknown]]"),
            "{printed}"
        );
        copy.routing.state = 9;
        assert!(copy_summary(&copy).contains("s[UNKNOWN]"));
    }

    #[test]
    fn millis_print_as_utc_dates() {
        assert_eq!(utc_millis(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(utc_millis(1_700_000_000_000), "2023-11-14T22:13:20.000Z");
        assert_eq!(utc_millis(951_782_400_123), "2000-02-29T00:00:00.123Z");
        assert_eq!(utc_millis(-1), "1969-12-31T23:59:59.999Z");
    }
}
