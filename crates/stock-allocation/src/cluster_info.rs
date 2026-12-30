//! `ClusterInfo`: the disk usage of each node and the size of each shard,
//! as the node stats last told the cluster manager, and the expected size
//! of a copy the allocators place.
//!
//! Ported from `ClusterInfo.java`, `DiskUsage.java` and
//! `DiskThresholdDecider.getExpectedShardSize` at 3.10.0. The host
//! gathers it (Java's `InternalClusterInfoService` polls node and index
//! stats); without it, as with Java's `EmptyClusterInfoService`, every
//! map is empty and the disk deciders say yes.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::routing::Index;
use oss_stock_cluster_state::routing::recovery::RecoverySource;
use oss_stock_cluster_state::routing::shard::ShardRouting;

use crate::copy::{Copy, ShardId};
use crate::deciders::resize;

/// `DiskUsage`: one data path of a node.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DiskUsage {
    /// The node's id.
    pub node_id: String,
    /// The node's name.
    pub node_name: String,
    /// The data path.
    pub path: String,
    /// Its size in bytes.
    pub total_bytes: i64,
    /// Its free bytes.
    pub free_bytes: i64,
}

impl DiskUsage {
    /// `getFreeDiskAsPercentage`: 100 when the size is unknown (zero).
    pub fn free_percent(&self) -> f64 {
        free_percent(self.free_bytes, self.total_bytes)
    }
}

/// `100.0 * ((double) free / total)`, or 100 for a zero total.
pub(crate) fn free_percent(free: i64, total: i64) -> f64 {
    if total == 0 {
        return 100.0;
    }
    #[allow(clippy::cast_precision_loss)]
    // ARITH: Java's long-to-double conversions, rounding as Java's do.
    let (free, total) = (free as f64, total as f64);
    100.0 * (free / total)
}

/// `ClusterInfo.ReservedSpace`: the bytes recoveries reserved on one data
/// path, and the shards they belong to.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReservedSpace {
    /// The bytes reserved.
    pub total: i64,
    /// The shards reserving them.
    pub shards: HashSet<ShardId>,
}

/// One shard's sizes as its primary and its replicas last reported them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ShardSizes {
    /// The primary's size in bytes.
    pub primary: Option<i64>,
    /// A replica's size in bytes.
    pub replica: Option<i64>,
}

/// `ClusterInfo`.
#[derive(Debug, Clone, Default)]
pub struct ClusterInfo {
    /// Each node's data path with the least free space.
    pub least_available: HashMap<String, DiskUsage>,
    /// Each node's data path with the most free space.
    pub most_available: HashMap<String, DiskUsage>,
    /// Shard sizes (Java's `[index][id][p]` and `[index][id][r]` keys).
    pub shard_sizes: HashMap<ShardId, ShardSizes>,
    /// The data path each copy the stats named lives on
    /// (`routingToDataPath`), by shard; a copy matches as Java's
    /// `ShardRouting.equals` matches.
    pub data_paths: HashMap<ShardId, Vec<(ShardRouting, String)>>,
    /// Reserved space by node id, then data path.
    pub reserved: HashMap<String, HashMap<String, ReservedSpace>>,
}

static EMPTY: LazyLock<ClusterInfo> = LazyLock::new(ClusterInfo::default);

impl ClusterInfo {
    /// `ClusterInfo.EMPTY`.
    pub fn empty() -> &'static ClusterInfo {
        &EMPTY
    }

    /// `getAvgTotalBytes` and `getAvgFreeByte`: over the paths with the
    /// most free space, 0 when there are none.
    pub fn averages(&self) -> (i64, i64) {
        let count = i64::try_from(self.most_available.len()).unwrap_or(i64::MAX);
        if count == 0 {
            return (0, 0);
        }
        // ARITH: Java sums longs and wraps, as these do.
        let (total, free) = self
            .most_available
            .values()
            .fold((0i64, 0i64), |(t, f), u| {
                (t.wrapping_add(u.total_bytes), f.wrapping_add(u.free_bytes))
            });
        (
            total.checked_div(count).unwrap_or(0),
            free.checked_div(count).unwrap_or(0),
        )
    }

    /// `getShardSize(shardRouting, defaultValue)`.
    pub fn shard_size(&self, copy: &Copy, default: i64) -> i64 {
        self.shard_sizes
            .get(&copy.shard)
            .and_then(|s| if copy.primary() { s.primary } else { s.replica })
            .unwrap_or(default)
    }

    /// `getDataPath(shardRouting)`.
    pub fn data_path(&self, copy: &Copy) -> Option<&str> {
        self.data_paths
            .get(&copy.shard)?
            .iter()
            .find(|(routing, _)| same_routing(routing, &copy.routing))
            .map(|(_, path)| path.as_str())
    }

    /// `getReservedSpace(nodeId, dataPath)`.
    pub fn reserved_space(&self, node: &str, path: &str) -> Option<&ReservedSpace> {
        self.reserved.get(node)?.get(path)
    }
}

/// `ShardRouting.equals` past the shard id: the unassigned info and what
/// `equalsIgnoringMetadata` compares.
fn same_routing(a: &ShardRouting, b: &ShardRouting) -> bool {
    a.primary == b.primary
        && a.current_node_id == b.current_node_id
        && a.relocating_node_id == b.relocating_node_id
        && a.allocation_id == b.allocation_id
        && a.state == b.state
        && a.recovery_source == b.recovery_source
        && a.unassigned_info == b.unassigned_info
}

/// `DiskThresholdDecider.getExpectedShardSize`: a resize target being
/// built from local shards is the sum of its source primaries' sizes;
/// any other copy, its own size; `default` when unknown. Snapshot sizes
/// are not ported: a copy restoring from a snapshot takes `default`.
pub fn expected_shard_size(
    copy: &Copy,
    default: i64,
    info: &ClusterInfo,
    state: &ClusterState,
) -> i64 {
    let resize_source = state
        .metadata
        .indices
        .get(&copy.shard.index.name)
        .and_then(|index| {
            // `getResizeSourceIndex`: keyed on the uuid alone.
            let name = index
                .settings
                .get("index.resize.source.name")
                .unwrap_or_default();
            let uuid = index.settings.get("index.resize.source.uuid")?;
            Some((index, name, uuid))
        });
    if let Some((index, name, uuid)) = resize_source
        && !copy.active()
        && matches!(
            copy.routing.recovery_source,
            Some(RecoverySource::LocalShards)
        )
    {
        let mut size: i64 = 0;
        let source = state
            .metadata
            .indices
            .get(name)
            .filter(|m| m.settings.get("index.uuid") == Some(uuid));
        if let Some(source) = source {
            let from = recover_from(copy.shard.id, resize::shards(source), resize::shards(index));
            let source_index = Index {
                name: name.to_owned(),
                uuid: uuid.to_owned(),
            };
            for id in from {
                let shard = ShardId::new(&source_index, id);
                let primary = state
                    .routing_table
                    .indices
                    .get(name)
                    .and_then(|t| t.shards.get(&id))
                    .and_then(|t| t.shards.iter().find(|c| c.primary));
                if let Some(primary) = primary {
                    let primary = Copy {
                        shard,
                        routing: primary.clone(),
                        unassigned_nanos: 0,
                    };
                    // ARITH: Java adds longs and wraps.
                    size = size.wrapping_add(info.shard_size(&primary, 0));
                }
            }
        }
        return if size == 0 { default } else { size };
    }
    if copy.unassigned()
        && matches!(
            copy.routing.recovery_source,
            Some(RecoverySource::Snapshot(_))
        )
    {
        return default;
    }
    info.shard_size(copy, default)
}

/// `IndexMetadata.selectRecoverFromShards` for a target already checked
/// by the resize decider: the source shards whose primaries a target
/// shard reads. Shapes Java would refuse read nothing.
fn recover_from(id: i32, source_shards: i32, target_shards: i32) -> Vec<i32> {
    if source_shards <= 0 || target_shards <= 0 || id >= target_shards {
        return Vec::new();
    }
    if source_shards > target_shards {
        let Some(factor) = source_shards
            .checked_div(target_shards)
            .filter(|f| f.checked_mul(target_shards) == Some(source_shards))
        else {
            return Vec::new();
        };
        // ARITH: factor * (id + 1) <= source_shards, an i32.
        let start = id.saturating_mul(factor);
        // ALLOC: at most the source's shard count.
        return (start..start.saturating_add(factor)).collect();
    }
    if source_shards < target_shards {
        let Some(factor) = target_shards
            .checked_div(source_shards)
            .filter(|f| f.checked_mul(source_shards) == Some(target_shards))
        else {
            return Vec::new();
        };
        return id.checked_div(factor).into_iter().collect();
    }
    vec![id]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shape_no_index_can_have_reads_no_source() {
        assert!(recover_from(2, 4, 2).is_empty());
        assert!(recover_from(0, -1, 1).is_empty());
        assert!(recover_from(0, 1, -1).is_empty());
        assert!(recover_from(0, 3, 2).is_empty());
        assert_eq!(recover_from(1, 4, 2), vec![2, 3]);
        assert_eq!(recover_from(3, 2, 4), vec![1]);
    }

    #[test]
    fn a_path_is_known_only_for_the_routing_stats_named() {
        let state = crate::testkit::decided("disk_percent");
        let named = copies(&state, "i")
            .into_iter()
            .find(|c| c.primary())
            .unwrap();
        let mut info = ClusterInfo::default();
        info.data_paths.insert(
            named.shard.clone(),
            vec![(named.routing.clone(), "/a".into())],
        );
        assert_eq!(info.data_path(&named), Some("/a"));
        let mut other = named.clone();
        other.routing.allocation_id = None;
        assert_eq!(info.data_path(&other), None);
        let mut other = named.clone();
        other.routing.recovery_source = Some(RecoverySource::EmptyStore);
        assert_eq!(info.data_path(&other), None);
        let mut other = named.clone();
        other.routing.primary = false;
        assert_eq!(info.data_path(&other), None);
        let mut other = named.clone();
        other.routing.relocating_node_id = Some("n9".into());
        assert_eq!(info.data_path(&other), None);
    }

    #[test]
    fn a_zero_sized_disk_reads_as_all_free() {
        assert!((free_percent(5, 0) - 100.0).abs() < f64::EPSILON);
        assert!((free_percent(1, 4) - 25.0).abs() < f64::EPSILON);
        let usage = DiskUsage {
            total_bytes: 1000,
            free_bytes: 250,
            ..DiskUsage::default()
        };
        assert!((usage.free_percent() - 25.0).abs() < f64::EPSILON);
    }

    #[test]
    fn averages_are_over_the_most_available_paths() {
        let mut info = ClusterInfo::default();
        assert_eq!(info.averages(), (0, 0));
        for (id, total, free) in [("a", 100, 10), ("b", 201, 31)] {
            let usage = DiskUsage {
                node_id: id.into(),
                total_bytes: total,
                free_bytes: free,
                ..DiskUsage::default()
            };
            info.most_available.insert(id.into(), usage);
        }
        assert_eq!(info.averages(), (150, 20));
    }

    fn copies(state: &ClusterState, index: &str) -> Vec<Copy> {
        let table = state.routing_table.indices.get(index).unwrap();
        table
            .shards
            .iter()
            .flat_map(|(id, t)| {
                t.shards.iter().map(move |r| Copy {
                    shard: ShardId::new(&table.index, *id),
                    routing: r.clone(),
                    unassigned_nanos: 0,
                })
            })
            .collect()
    }

    #[test]
    fn a_restoring_copy_takes_the_default_and_others_their_size() {
        let state = crate::testkit::decided("restore_in_progress");
        let mut info = ClusterInfo::default();
        let mut restoring = 0;
        for (name, _) in state.routing_table.indices.iter() {
            for copy in copies(&state, name) {
                let sizes = ShardSizes {
                    primary: Some(7),
                    replica: Some(9),
                };
                info.shard_sizes.insert(copy.shard.clone(), sizes);
                let size = expected_shard_size(&copy, -1, &info, &state);
                if copy.unassigned()
                    && matches!(
                        copy.routing.recovery_source,
                        Some(RecoverySource::Snapshot(_))
                    )
                {
                    restoring += 1;
                    assert_eq!(size, -1);
                } else {
                    assert_eq!(size, if copy.primary() { 7 } else { 9 });
                }
            }
        }
        assert!(restoring > 0, "no restoring copy recorded");
    }

    #[test]
    fn a_resize_target_with_no_known_source_size_takes_the_default() {
        let state = crate::testkit::decided("disk_shrink");
        let info = ClusterInfo::default();
        for copy in copies(&state, "w") {
            assert_eq!(expected_shard_size(&copy, -5, &info, &state), -5);
        }
        let mut orphaned = state.clone();
        let index = orphaned.metadata.indices.make_mut("w").unwrap();
        index.settings.0.insert(
            "index.resize.source.uuid".into(),
            oss_stock_cluster_state::wire::settings::SettingValue::String("gone".into()),
        );
        let mut sized = ClusterInfo::default();
        for copy in copies(&state, "big") {
            sized.shard_sizes.insert(
                copy.shard.clone(),
                ShardSizes {
                    primary: Some(5),
                    replica: None,
                },
            );
        }
        for copy in copies(&orphaned, "w") {
            assert_eq!(expected_shard_size(&copy, -5, &sized, &orphaned), -5);
            assert_eq!(expected_shard_size(&copy, -5, &sized, &state), 10);
        }
    }

    #[test]
    fn a_target_reads_the_source_shards_its_shape_names() {
        assert_eq!(recover_from(1, 4, 2), vec![2, 3]);
        assert_eq!(recover_from(3, 2, 4), vec![1]);
        assert_eq!(recover_from(1, 3, 3), vec![1]);
        assert!(recover_from(2, 3, 2).is_empty());
        assert!(recover_from(0, 3, 2).is_empty());
        assert!(recover_from(0, 2, 3).is_empty());
        assert!(recover_from(0, 0, 3).is_empty());
    }
}
