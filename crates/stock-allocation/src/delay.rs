//! The monotonic times copies became unassigned, kept between rounds, and
//! when the next delayed copy may be allocated.
//!
//! Java keeps `UnassignedInfo.unassignedTimeNanos` on the cluster manager
//! only: the wire does not carry it, and a node that reads a state resets
//! it to its own clock, forgetting the delay already served. A
//! [`DelayClock`] is that field for the states a Rust manager made: each
//! round returns one, and the next round reads it. Ported from
//! `UnassignedInfo.findNextDelayedAllocation` and
//! `getNumberOfDelayedUnassigned` at 3.10.0.

use std::collections::HashMap;

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::routing::shard::UnassignedInfo;
use oss_stock_cluster_state::wire::settings::Settings;

use crate::copy::{Copy, ShardId};
use crate::error::AllocationError;
use crate::unassigned::{node_left_timeout_nanos, remaining_delay};

/// What tells one unassigned copy from another: its shard, whether it is
/// the primary, and its unassigned info's reason and wall time. Two
/// replicas of a shard unassigned for one reason in the same millisecond
/// share a key, and so a time; they left within that millisecond, so
/// their delays differ by less than it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    index_uuid: String,
    shard: i32,
    primary: bool,
    reason: u8,
    millis: i64,
}

impl Key {
    fn of(shard: &ShardId, primary: bool, info: &UnassignedInfo) -> Self {
        Self {
            index_uuid: shard.index.uuid.clone(),
            shard: shard.id,
            primary,
            reason: info.reason,
            millis: info.unassigned_time_millis,
        }
    }
}

/// The unassigned copies' monotonic times, in nanos.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DelayClock {
    nanos: HashMap<Key, i64>,
}

impl DelayClock {
    /// A clock that knows no copy: every copy is unassigned since the
    /// state was read.
    pub fn new() -> Self {
        Self::default()
    }

    /// The time of every unassigned copy of `state`, read at `read_nanos`:
    /// a manager that takes over a state it did not make counts each copy
    /// from then, as Java's resets the time of a state it reads, and keeps
    /// that time across its rounds.
    ///
    /// # Errors
    ///
    /// [`AllocationError::Inconsistent`] for a routing table that
    /// contradicts itself.
    pub fn read(state: &ClusterState, read_nanos: i64) -> Result<Self, AllocationError> {
        let nodes = crate::nodes::RoutingNodes::new(state, &Self::new(), read_nanos)?;
        Ok(Self::of(nodes.unassigned().iter().chain(nodes.ignored())))
    }

    /// The time of each unassigned copy in `copies`.
    pub(crate) fn of<'a>(copies: impl Iterator<Item = &'a Copy>) -> Self {
        let mut clock = Self::new();
        for copy in copies {
            if let Some(info) = copy.unassigned_info() {
                // ALLOC: one entry per unassigned copy of the state.
                clock.nanos.insert(
                    Key::of(&copy.shard, copy.primary(), info),
                    copy.unassigned_nanos,
                );
            }
        }
        clock
    }

    /// The nanos the copy became unassigned, when this clock saw it.
    pub fn nanos(&self, shard: &ShardId, primary: bool, info: &UnassignedInfo) -> Option<i64> {
        self.nanos.get(&Key::of(shard, primary, info)).copied()
    }

    /// How many copies it knows.
    pub fn len(&self) -> usize {
        self.nanos.len()
    }

    /// Whether it knows none.
    pub fn is_empty(&self) -> bool {
        self.nanos.is_empty()
    }
}

/// `findNextDelayedAllocation`: the nanos until the first delayed copy may
/// be allocated, at `now`, or `None` when no copy is delayed (Java's -1).
/// A copy the clock does not know is unassigned since `read_nanos`.
///
/// # Errors
///
/// [`AllocationError::IndexNotFound`] for a copy of an index the metadata
/// lacks; [`AllocationError::Setting`] for a timeout that does not parse.
pub fn next_delayed_allocation(
    state: &ClusterState,
    cluster_settings: &Settings,
    clock: &DelayClock,
    read_nanos: i64,
    now: i64,
) -> Result<Option<i64>, AllocationError> {
    let mut next: Option<i64> = None;
    for (name, table) in state.routing_table.indices.iter() {
        let metadata =
            state
                .metadata
                .indices
                .get(name)
                .ok_or_else(|| AllocationError::IndexNotFound {
                    index: name.clone(),
                })?;
        for (_, shard_table) in table.shards.iter() {
            let shard = ShardId::new(&table.index, shard_table.shard_id);
            for copy in &shard_table.shards {
                let Some(info) = copy.unassigned_info.as_ref().filter(|i| i.delayed) else {
                    continue;
                };
                if copy.current_node_id.is_some() {
                    continue;
                }
                let since = clock
                    .nanos(&shard, copy.primary, info)
                    .unwrap_or(read_nanos);
                let timeout = node_left_timeout_nanos(&metadata.settings, cluster_settings)?;
                let left = remaining_delay(now, since, timeout);
                next = Some(next.map_or(left, |n| n.min(left)));
            }
        }
    }
    Ok(next)
}

/// `getNumberOfDelayedUnassigned`.
pub fn delayed_unassigned_count(state: &ClusterState) -> usize {
    state
        .routing_table
        .indices
        .iter()
        .flat_map(|(_, t)| t.shards.iter())
        .flat_map(|(_, s)| s.shards.iter())
        .filter(|c| {
            c.current_node_id.is_none() && c.unassigned_info.as_ref().is_some_and(|i| i.delayed)
        })
        .count()
}
