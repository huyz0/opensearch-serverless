//! The health of a stock cluster state, as Java 3.10.0 computes it
//! (`ClusterStateHealth`, `ClusterIndexHealth`, `ClusterShardHealth`).

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_stock_cluster_state::routing::recovery::RecoverySource;
use oss_stock_cluster_state::routing::shard::{ShardRouting, state};
use oss_stock_cluster_state::routing::{IndexRoutingTable, IndexShardRoutingTable};

/// `ClusterHealthStatus`, in its order: a larger value is worse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Status {
    Green = 0,
    Yellow = 1,
    Red = 2,
}

impl Status {
    /// The lower-case name Java renders.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Green => "green",
            Self::Yellow => "yellow",
            Self::Red => "red",
        }
    }

    /// The status a `wait_for_status` value names, case ignored.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        match text.to_ascii_lowercase().as_str() {
            "green" => Some(Self::Green),
            "yellow" => Some(Self::Yellow),
            "red" => Some(Self::Red),
            _ => None,
        }
    }
}

/// The copy counts every level of health carries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub(crate) active_primary: u32,
    pub(crate) active: u32,
    pub(crate) relocating: u32,
    pub(crate) initializing: u32,
    pub(crate) unassigned: u32,
    pub(crate) delayed_unassigned: u32,
}

impl Counts {
    fn add(&mut self, other: &Self) {
        self.active_primary = self.active_primary.saturating_add(other.active_primary);
        self.active = self.active.saturating_add(other.active);
        self.relocating = self.relocating.saturating_add(other.relocating);
        self.initializing = self.initializing.saturating_add(other.initializing);
        self.unassigned = self.unassigned.saturating_add(other.unassigned);
        self.delayed_unassigned = self
            .delayed_unassigned
            .saturating_add(other.delayed_unassigned);
    }
}

/// One shard's health (`ClusterShardHealth`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ShardHealth {
    pub(crate) id: i32,
    pub(crate) status: Status,
    pub(crate) primary_active: bool,
    pub(crate) counts: Counts,
}

/// One index's health (`ClusterIndexHealth`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct IndexHealth {
    pub(crate) name: String,
    pub(crate) status: Status,
    pub(crate) shards_wanted: i64,
    pub(crate) replicas_wanted: i64,
    pub(crate) counts: Counts,
    /// Kept only at the shards level.
    pub(crate) shards: Vec<ShardHealth>,
}

/// The health of a set of indices in one state (`ClusterStateHealth`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StateHealth {
    pub(crate) status: Status,
    pub(crate) nodes: u32,
    pub(crate) data_nodes: u32,
    pub(crate) has_manager: bool,
    pub(crate) counts: Counts,
    pub(crate) active_percent: f64,
    /// Kept only at the indices and shards levels, in the order resolved.
    pub(crate) indices: Vec<IndexHealth>,
}

/// How much detail a health keeps (`ClusterHealthRequest.Level`; the
/// awareness level is refused before this).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Level {
    Cluster,
    Indices,
    Shards,
}

/// `AllocationStatus.DECIDERS_NO`.
const DECIDERS_NO: u8 = 0;
const SEARCH_ONLY: &str = "index.blocks.search_only";

fn active(s: &ShardRouting) -> bool {
    matches!(
        s.state,
        state::STARTED | state::RELOCATING | state::SPLITTING
    )
}

fn search_only(index: &IndexMetadata) -> bool {
    index.settings.get(SEARCH_ONLY).is_some_and(|v| v == "true")
}

fn setting_int(index: &IndexMetadata, key: &str, default: i64) -> i64 {
    index
        .settings
        .get(key)
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// `ClusterShardHealth.getInactivePrimaryHealth`.
fn inactive_primary(primary: &ShardRouting) -> Status {
    let Some(info) = &primary.unassigned_info else {
        return Status::Red;
    };
    let quiet_source = matches!(
        primary.recovery_source,
        Some(
            RecoverySource::EmptyStore | RecoverySource::LocalShards | RecoverySource::Snapshot(_)
        )
    );
    if info.last_allocation_status != DECIDERS_NO && info.failed_allocations == 0 && quiet_source {
        Status::Yellow
    } else {
        Status::Red
    }
}

/// `ClusterShardHealth.getShardHealth`.
fn shard_status(
    primary: Option<&ShardRouting>,
    active_copies: u32,
    total: usize,
    search_only: bool,
) -> Status {
    let total = u32::try_from(total).unwrap_or(u32::MAX);
    match primary {
        None if search_only => {
            if active_copies < total {
                Status::Yellow
            } else {
                Status::Green
            }
        }
        None => Status::Red,
        Some(p) if active(p) => {
            if active_copies == total {
                Status::Green
            } else {
                Status::Yellow
            }
        }
        Some(p) => inactive_primary(p),
    }
}

/// `new ClusterShardHealth(id, table, searchOnly)`.
fn shard(table: &IndexShardRoutingTable, search_only: bool) -> ShardHealth {
    let mut counts = Counts::default();
    for copy in &table.shards {
        if active(copy) {
            counts.active = counts.active.saturating_add(1);
            if copy.state == state::RELOCATING {
                counts.relocating = counts.relocating.saturating_add(1);
            }
        } else if copy.state == state::INITIALIZING {
            counts.initializing = counts.initializing.saturating_add(1);
        } else if copy.state == state::UNASSIGNED {
            counts.unassigned = counts.unassigned.saturating_add(1);
            if copy.unassigned_info.as_ref().is_some_and(|i| i.delayed) {
                counts.delayed_unassigned = counts.delayed_unassigned.saturating_add(1);
            }
        }
    }
    // The last primary listed, as `IndexShardRoutingTable` keeps it.
    let primary = table.shards.iter().rev().find(|s| s.primary);
    let primary_active = primary.is_some_and(active);
    if primary_active {
        counts.active_primary = 1;
    }
    ShardHealth {
        id: table.shard_id,
        status: shard_status(primary, counts.active, table.shards.len(), search_only),
        primary_active,
        counts,
    }
}

/// `new ClusterIndexHealth(metadata, routing, level)`.
fn index(metadata: &IndexMetadata, routing: &IndexRoutingTable, level: Level) -> IndexHealth {
    let search_only = search_only(metadata);
    let mut status = Status::Green;
    let mut counts = Counts::default();
    // ALLOC: one entry a shard of the index, at the shards level only.
    let mut shards = Vec::new();
    // Java judges a search-only index shard by shard at the cluster level
    // too; at the indices level a search-only shard with no primary is
    // green, whatever its replicas.
    let by_shard = level == Level::Shards || (level == Level::Cluster && search_only);
    for (_, table) in routing.shards.iter() {
        let health = shard(table, search_only);
        counts.add(&health.counts);
        let no_primary = !table.shards.iter().any(|s| s.primary);
        status = if !by_shard && search_only && no_primary {
            status.max(Status::Green)
        } else {
            status.max(health.status)
        };
        if level == Level::Shards {
            shards.push(health);
        }
    }
    if routing.shards.is_empty() {
        status = Status::Red;
    }
    IndexHealth {
        // ALLOC: the index name, once an index reported.
        name: metadata.name.clone(),
        status,
        shards_wanted: setting_int(metadata, "index.number_of_shards", 1),
        replicas_wanted: setting_int(metadata, "index.number_of_replicas", 1),
        counts,
        shards,
    }
}

/// `new ClusterStateHealth(state, concreteIndices, level)`: the health of
/// `indices`, names already resolved; a name with no routing is skipped.
pub(crate) fn health(state: &ClusterState, indices: &[String], level: Level) -> StateHealth {
    let nodes = &state.nodes;
    let mut status = Status::Green;
    let mut counts = Counts::default();
    // ALLOC: one entry an index reported, at the indices and shards levels.
    let mut kept = Vec::new();
    let mut search_only_red = false;
    for name in indices {
        let (Some(routing), Some(metadata)) = (
            state.routing_table.indices.get(name),
            state.metadata.indices.get(name),
        ) else {
            continue;
        };
        let health = index(metadata, routing, level);
        counts.add(&health.counts);
        status = status.max(health.status);
        if search_only(metadata) && health.counts.unassigned > 0 && health.counts.active == 0 {
            search_only_red = true;
        }
        if level != Level::Cluster {
            kept.push(health);
        }
    }
    if search_only_red
        || state
            .blocks
            .global
            .as_slice()
            .iter()
            .any(|b| b.status == "SERVICE_UNAVAILABLE")
    {
        status = Status::Red;
    }
    let active_percent = if status == Status::Green {
        100.0
    } else {
        let (mut active_copies, mut total) = (0u64, 0u64);
        for (_, index) in state.routing_table.indices.iter() {
            for (_, table) in index.shards.iter() {
                for copy in &table.shards {
                    total = total.saturating_add(1);
                    if active(copy) {
                        active_copies = active_copies.saturating_add(1);
                    }
                }
            }
        }
        #[allow(clippy::cast_precision_loss, reason = "Java divides doubles")]
        let percent = active_copies as f64 / total as f64 * 100.0;
        percent
    };
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    StateHealth {
        status,
        nodes: count(nodes.nodes.len()),
        data_nodes: count(
            nodes
                .nodes
                .iter()
                .filter(|(_, n)| n.roles.iter().any(|r| r.can_contain_data))
                .count(),
        ),
        has_manager: nodes.cluster_manager.is_some(),
        counts,
        active_percent,
        indices: kept,
    }
}

#[cfg(test)]
#[path = "compute_tests.rs"]
pub(crate) mod tests;
