//! `ShardRouting.toXContent`: one copy of a shard, with its recovery source
//! and unassigned info.

use oss_stock_cluster_state::routing::recovery::RecoverySource;
use oss_stock_cluster_state::routing::shard::{ShardRouting, UnassignedInfo, state};

use super::super::json;
use super::render::NotRendered;

/// `UnassignedInfo.Reason`, by ordinal.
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
    "CHILD_SHARD_CREATED",
];

/// `UnassignedInfo.AllocationStatus.value()`, by id.
const STATUSES: [&str; 6] = [
    "deciders_no",
    "no_valid_shard_copy",
    "deciders_throttled",
    "fetching_shard_data",
    "delayed_allocation",
    "no_attempt",
];

fn state_name(s: u8) -> &'static str {
    match s {
        state::UNASSIGNED => "UNASSIGNED",
        state::INITIALIZING => "INITIALIZING",
        state::STARTED => "STARTED",
        state::RELOCATING => "RELOCATING",
        state::SPLITTING => "SPLITTING",
        _ => "UNKNOWN",
    }
}

/// `Version.MASK`: the bit an OpenSearch version id carries on the wire.
const VERSION_MASK: u32 = 0x0800_0000;

/// `Version.toString` of a version id as the wire carries it.
fn version_text(id: i32) -> String {
    let mut id = id.unsigned_abs();
    if id & VERSION_MASK != 0 {
        id ^= VERSION_MASK;
    }
    let (major, minor, revision, build) = (
        id / 1_000_000 % 100,
        id / 10_000 % 100,
        id / 100 % 100,
        id % 100,
    );
    let suffix = match build {
        0..25 => format!("-alpha{build}"),
        25..50 => format!("-beta{}", build.saturating_sub(25)),
        50..99 => format!("-rc{}", build.saturating_sub(50)),
        _ => String::new(),
    };
    format!("{major}.{minor}.{revision}{suffix}")
}

fn recovery(out: &mut Vec<u8>, source: &RecoverySource) {
    json::key(out, "recovery_source");
    out.push(b'{');
    match source {
        RecoverySource::EmptyStore => json::text(out, "type", "EMPTY_STORE"),
        RecoverySource::ExistingStore {
            bootstrap_new_history_uuid,
        } => {
            json::text(out, "type", "EXISTING_STORE");
            json::boolean(
                out,
                "bootstrap_new_history_uuid",
                *bootstrap_new_history_uuid,
            );
        }
        RecoverySource::Peer => json::text(out, "type", "PEER"),
        RecoverySource::Snapshot(s) => {
            json::text(out, "type", "SNAPSHOT");
            json::text(out, "repository", &s.repository);
            json::text(out, "snapshot", &s.snapshot_name);
            json::text(out, "version", &version_text(s.version));
            json::text(out, "index", &s.index.name);
            json::text(out, "restoreUUID", &s.restore_uuid);
            json::boolean(out, "isSearchableSnapshot", s.searchable);
            json::boolean(
                out,
                "remoteStoreIndexShallowCopy",
                s.remote_store_shallow_copy,
            );
            optional(
                out,
                "sourceRemoteStoreRepository",
                s.source_remote_store_repository.as_deref(),
            );
            optional(
                out,
                "sourceRemoteTranslogRepository",
                s.source_remote_translog_repository.as_deref(),
            );
        }
        RecoverySource::LocalShards => json::text(out, "type", "LOCAL_SHARDS"),
        RecoverySource::RemoteStore {
            restore_uuid,
            version,
            index,
        } => {
            json::text(out, "type", "REMOTE_STORE");
            json::text(out, "version", &version_text(*version));
            json::text(out, "index", &index.name);
            json::text(out, "restoreUUID", restore_uuid);
        }
        RecoverySource::InPlaceSplitShard => json::text(out, "type", "IN_PLACE_SPLIT_SHARD"),
    }
    out.push(b'}');
}

fn optional(out: &mut Vec<u8>, name: &str, value: Option<&str>) {
    match value {
        Some(v) => json::text(out, name, v),
        None => json::raw(out, name, "null"),
    }
}

/// `date_optional_time` in UTC with milliseconds, as the formatter prints.
// ARITH: |days| is at most i64::MAX / 86.4e6, about 1.1e11, and every step is bounded by the era's length.
#[allow(clippy::arithmetic_side_effects)]
fn timestamp(millis: i64) -> String {
    let secs = millis.div_euclid(1000);
    let ms = millis.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil from days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{ms:03}Z",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

fn unassigned(out: &mut Vec<u8>, info: &UnassignedInfo) -> Result<(), NotRendered> {
    if info.failure.is_some() {
        return Err(NotRendered("the failure of an unassigned shard".to_owned()));
    }
    json::key(out, "unassigned_info");
    out.push(b'{');
    json::text(
        out,
        "reason",
        REASONS
            .get(usize::from(info.reason))
            .copied()
            .unwrap_or("UNKNOWN"),
    );
    json::text(out, "at", &timestamp(info.unassigned_time_millis));
    if info.failed_allocations > 0 {
        json::int(out, "failed_attempts", info.failed_allocations);
    }
    if !info.failed_node_ids.is_empty() {
        json::key(out, "failed_nodes");
        out.push(b'[');
        for (i, id) in info.failed_node_ids.as_slice().iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            json::string(out, id);
        }
        out.push(b']');
    }
    json::boolean(out, "delayed", info.delayed);
    if let Some(message) = &info.message {
        json::text(out, "details", message);
    }
    json::text(
        out,
        "allocation_status",
        STATUSES
            .get(usize::from(info.last_allocation_status))
            .copied()
            .unwrap_or("unknown"),
    );
    out.push(b'}');
    Ok(())
}

/// `ShardRouting.toXContent`, as an array element.
pub(super) fn shard(
    out: &mut Vec<u8>,
    s: &ShardRouting,
    index: &str,
    id: i32,
) -> Result<(), NotRendered> {
    if !matches!(out.last(), Some(b'[')) {
        out.push(b',');
    }
    out.push(b'{');
    json::text(out, "state", state_name(s.state));
    json::boolean(out, "primary", s.primary);
    json::boolean(out, "searchOnly", s.search_only);
    optional(out, "node", s.current_node_id.as_deref());
    optional(out, "relocating_node", s.relocating_node_id.as_deref());
    json::int(out, "shard", id);
    json::text(out, "index", index);
    // `UNAVAILABLE_EXPECTED_SHARD_SIZE` (-1) is not rendered.
    if let Some(size) = s.expected_shard_size.filter(|&size| size != -1) {
        json::int(out, "expected_shard_size_in_bytes", size);
    }
    if let Some(source) = &s.recovery_source {
        recovery(out, source);
    }
    if let Some(a) = &s.allocation_id {
        json::key(out, "allocation_id");
        out.push(b'{');
        json::text(out, "id", &a.id);
        if let Some(r) = &a.relocation_id {
            json::text(out, "relocation_id", r);
        }
        if let Some(children) = &a.split_child_ids {
            json::key(out, "split_child_allocation_ids");
            out.push(b'[');
            for (i, c) in children.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                json::string(out, c);
            }
            out.push(b']');
        }
        if let Some(p) = &a.parent_id {
            json::text(out, "parent_allocation_id", p);
        }
        out.push(b'}');
    }
    if let Some(info) = &s.unassigned_info {
        unassigned(out, info)?;
    }
    out.push(b'}');
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{timestamp, version_text};

    #[test]
    fn versions_print_as_javas_version_to_string() {
        // 3.10.0 as `Version.computeID` writes it, and unmasked.
        assert_eq!(version_text(3_100_099 ^ 0x0800_0000), "3.10.0");
        assert_eq!(version_text(3_100_099), "3.10.0");
        assert_eq!(version_text(2_190_001 ^ 0x0800_0000), "2.19.0-alpha1");
        assert_eq!(version_text(3_000_026 ^ 0x0800_0000), "3.0.0-beta1");
        assert_eq!(version_text(3_000_051 ^ 0x0800_0000), "3.0.0-rc1");
    }

    #[test]
    fn timestamps_print_as_date_optional_time() {
        assert_eq!(timestamp(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(timestamp(1_766_620_800_123), "2025-12-25T00:00:00.123Z");
        assert_eq!(timestamp(951_782_400_000), "2000-02-29T00:00:00.000Z");
    }
}
