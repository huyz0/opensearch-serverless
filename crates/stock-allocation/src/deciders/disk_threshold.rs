//! `DiskThresholdDecider`: no copy goes to a node past the low watermark
//! (a new empty primary may, up to the high one), none goes where it
//! would pass the high watermark, and none stays on a disk past it.
//!
//! Ported from `DiskThresholdDecider.java` at 3.10.0. Disk usages and
//! shard sizes come from the round's [`ClusterInfo`]; without them the
//! decider says yes, as Java's does with no cluster info service.

use oss_stock_cluster_state::routing::recovery::RecoverySource;

use super::disk_settings::{DiskRound, HIGH, LOW};
use super::pool::{Pool, index_pool, node_pool};
use super::{Answer, Decider};
use crate::allocation::RoutingAllocation;
use crate::cluster_info::{ClusterInfo, DiskUsage, expected_shard_size, free_percent};
use crate::copy::Copy;
use crate::decision::{Decision, Kind};
use crate::error::AllocationError;
use crate::java_text::{byte_size, double};
use crate::nodes::RoutingNode;

const NAME: &str = "disk_threshold";

/// The decider.
pub struct DiskThreshold;

impl Decider for DiskThreshold {
    fn can_allocate_on(
        &self,
        copy: &Copy,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        if let Some(decision) = pools(copy, node, round)? {
            return Ok(decision);
        }
        let disk = round.disk()?;
        let settings = &disk.settings;
        let info = round.cluster_info();
        if let Some(decision) = early(disk, round, &info.most_available) {
            return Ok(decision);
        }
        let usage = usage(node, round, disk, &info.most_available, false);
        let free_pct = usage.free_percent();
        let free = usage.free_bytes();
        if free < 0 {
            let relocating = relocating_size(node, false, &usage.disk.path, round);
            // ARITH: Java adds longs and wraps.
            let space = free.wrapping_add(relocating);
            return Ok(round.decision(Kind::No, NAME, || {
                format!(
                    "the node has fewer free bytes remaining than the total size of all incoming shards: free space [{space}B], relocating shards [{relocating}B]"
                )
            }));
        }
        let fresh = copy.primary()
            && !copy.active()
            && matches!(
                copy.routing.recovery_source,
                Some(RecoverySource::EmptyStore)
            );
        let low_raw = round.settings().get(LOW).unwrap_or("85%");
        let high_raw = round.settings().get(HIGH).unwrap_or("90%");
        if free < settings.free_bytes_low {
            return Ok(if !fresh {
                round.decision(Kind::No, NAME, || {
                    format!(
                        "the node is above the low watermark cluster setting [{LOW}={low_raw}], having less than the minimum required [{}] free space, actual free: [{}]",
                        byte_size(settings.free_bytes_low),
                        byte_size(free)
                    )
                })
            } else if free > settings.free_bytes_high {
                fresh_primary(round)
            } else {
                round.decision(Kind::No, NAME, || {
                    format!(
                        "the node is above the high watermark cluster setting [{HIGH}={high_raw}], having less than the minimum required [{}] free space, actual free: [{}]",
                        byte_size(settings.free_bytes_high),
                        byte_size(free)
                    )
                })
            });
        }
        let used_low = 100.0 - settings.free_percent_low;
        let used_high = 100.0 - settings.free_percent_high;
        if free_pct < settings.free_percent_low {
            return Ok(if !fresh {
                round.decision(Kind::No, NAME, || {
                    format!(
                        "the node is above the low watermark cluster setting [{LOW}={low_raw}], using more disk space than the maximum allowed [{}%], actual free: [{}%]",
                        double(used_low),
                        double(free_pct)
                    )
                })
            } else if free_pct > settings.free_percent_high {
                fresh_primary(round)
            } else {
                round.decision(Kind::No, NAME, || {
                    format!(
                        "the node is above the high watermark cluster setting [{HIGH}={high_raw}], using more disk space than the maximum allowed [{}%], actual free: [{}%]",
                        double(used_high),
                        double(free_pct)
                    )
                })
            });
        }
        let size = expected_shard_size(copy, 0, info, round.state());
        // ARITH: Java subtracts longs and wraps.
        let free_after = free.wrapping_sub(size);
        let free_percent_after =
            crate::cluster_info::free_percent(free_after, usage.disk.total_bytes);
        if free_after < settings.free_bytes_high {
            return Ok(round.decision(Kind::No, NAME, || {
                format!(
                    "allocating the shard to this node will bring the node above the high watermark cluster setting [{HIGH}={high_raw}] and cause it to have less than the minimum required [{}] of free space (free: [{}], estimated shard size: [{}])",
                    byte_size(settings.free_bytes_high),
                    byte_size(free),
                    byte_size(size)
                )
            }));
        }
        if free_percent_after < settings.free_percent_high {
            return Ok(round.decision(Kind::No, NAME, || {
                format!(
                    "allocating the shard to this node will bring the node above the high watermark cluster setting [{HIGH}={high_raw}] and cause it to use more disk space than the maximum allowed [{}%] (free space after shard added: [{}%])",
                    double(used_high),
                    double(free_percent_after)
                )
            }));
        }
        Ok(round.decision(Kind::Yes, NAME, || {
            format!(
                "enough disk for shard on node, free: [{}], shard size: [{}], free after allocating shard: [{}]",
                byte_size(free),
                byte_size(size),
                byte_size(free_after)
            )
        }))
    }

    fn can_remain(&self, copy: &Copy, node: &RoutingNode, round: &RoutingAllocation<'_>) -> Answer {
        if copy.node() != Some(node.id.as_str()) {
            return Err(AllocationError::inconsistent(format!(
                "Shard [{}] is not allocated on node: [{}]",
                copy.shard, node.id
            )));
        }
        if let Some(decision) = pools(copy, node, round)? {
            return Ok(decision);
        }
        let disk = round.disk()?;
        let settings = &disk.settings;
        let info = round.cluster_info();
        if let Some(decision) = early(disk, round, &info.least_available) {
            return Ok(decision);
        }
        let usage = usage(node, round, disk, &info.least_available, true);
        let free_pct = usage.free_percent();
        let free = usage.free_bytes();
        if info.data_path(copy) != Some(usage.disk.path.as_str()) {
            return Ok(round.decision(Kind::Yes, NAME, || {
                "this shard is not allocated on the most utilized disk and can remain".to_owned()
            }));
        }
        if free < 0 {
            let relocating = relocating_size(node, true, &usage.disk.path, round);
            // ARITH: Java adds longs and wraps.
            let space = free.wrapping_add(relocating);
            return Ok(round.decision(Kind::No, NAME, || {
                format!(
                    "the shard cannot remain on this node because the node has fewer free bytes remaining than the total size of all incoming shards: free space [{space}], relocating shards [{relocating}]"
                )
            }));
        }
        let high_raw = round.settings().get(HIGH).unwrap_or("90%");
        if free < settings.free_bytes_high {
            return Ok(round.decision(Kind::No, NAME, || {
                format!(
                    "the shard cannot remain on this node because it is above the high watermark cluster setting [{HIGH}={high_raw}] and there is less than the required [{}] free space on node, actual free: [{}]",
                    byte_size(settings.free_bytes_high),
                    byte_size(free)
                )
            }));
        }
        if free_pct < settings.free_percent_high {
            return Ok(round.decision(Kind::No, NAME, || {
                format!(
                    "the shard cannot remain on this node because it is above the high watermark cluster setting [{HIGH}={high_raw}] and there is less than the required [{}%] free disk on node, actual free: [{}%]",
                    double(settings.free_percent_high),
                    double(free_pct)
                )
            }));
        }
        Ok(round.decision(Kind::Yes, NAME, || {
            format!(
                "there is enough disk on this node for the shard to remain, free: [{}]",
                byte_size(free)
            )
        }))
    }
}

fn fresh_primary(round: &RoutingAllocation<'_>) -> Decision {
    round.decision(Kind::Yes, NAME, || {
        "the node is above the low watermark, but less than the high watermark, and this primary shard has never been allocated before".to_owned()
    })
}

/// The remote-capable pools are the warm decider's: there this one
/// always says yes, and a remote-capable copy goes nowhere else.
fn pools(
    copy: &Copy,
    node: &RoutingNode,
    round: &RoutingAllocation<'_>,
) -> Result<Option<Decision>, AllocationError> {
    let shard_pool = index_pool(round.index(&copy.shard)?);
    if shard_pool != Pool::RemoteCapable {
        return Ok(None);
    }
    Ok(Some(
        if node_pool(node.node.as_ref()) == Pool::RemoteCapable {
            Decision::Always
        } else {
            Decision::NO
        },
    ))
}

/// `earlyTerminate`.
fn early(
    disk: &DiskRound,
    round: &RoutingAllocation<'_>,
    usages: &std::collections::HashMap<String, DiskUsage>,
) -> Option<Decision> {
    if !disk.settings.enabled {
        return Some(round.decision(Kind::Yes, NAME, || {
            "the disk threshold decider is disabled".to_owned()
        }));
    }
    if !disk.settings.single_node && disk.data_nodes <= 1 {
        return Some(round.decision(Kind::Yes, NAME, || {
            "there is only a single data node present".to_owned()
        }));
    }
    if usages.is_empty() {
        return Some(round.decision(Kind::Yes, NAME, || "disk usages are unavailable".to_owned()));
    }
    None
}

/// `DiskUsageWithRelocations`.
struct Usage {
    disk: DiskUsage,
    relocating: i64,
}

impl Usage {
    fn free_bytes(&self) -> i64 {
        self.disk
            .free_bytes
            .checked_sub(self.relocating)
            .unwrap_or(i64::MAX)
    }

    fn free_percent(&self) -> f64 {
        free_percent(self.free_bytes(), self.disk.total_bytes)
    }
}

/// `getDiskUsage`: the node's usage, or the average over the nodes for a
/// node with none, less what is moving to it.
fn usage(
    node: &RoutingNode,
    round: &RoutingAllocation<'_>,
    round_disk: &DiskRound,
    usages: &std::collections::HashMap<String, DiskUsage>,
    subtract_leaving: bool,
) -> Usage {
    let disk = usages.get(&node.id).cloned().unwrap_or_else(|| {
        let (total, free) = round_disk.averages;
        DiskUsage {
            node_id: node.id.clone(),
            node_name: node
                .node
                .as_ref()
                .map(|n| n.name.clone())
                .unwrap_or_default(),
            path: "_na_".to_owned(),
            total_bytes: total,
            free_bytes: free,
        }
    });
    let relocating = if round_disk.settings.include_relocations {
        relocating_size(node, subtract_leaving, &disk.path, round)
    } else {
        0
    };
    Usage { disk, relocating }
}

/// `sizeOfRelocatingShards`: the space recoveries reserved on the path,
/// plus incoming relocations not yet reserved, less (when asked) the
/// copies leaving from that path.
fn relocating_size(
    node: &RoutingNode,
    subtract_leaving: bool,
    path: &str,
    round: &RoutingAllocation<'_>,
) -> i64 {
    let info: &ClusterInfo = round.cluster_info();
    let reserved = info.reserved_space(&node.id, path);
    let mut total = reserved.map_or(0, |r| r.total);
    let nodes = round.routing_nodes();
    // ALLOC: one reference per copy on the node.
    let copies: Vec<&Copy> = nodes
        .slots_on(&node.id)
        .into_iter()
        .filter_map(|slot| nodes.at(slot))
        .collect();
    for copy in copies.iter().filter(|c| c.initializing()) {
        let reserving = reserved.is_some_and(|r| r.shards.contains(&copy.shard));
        if copy.relocating_node().is_none() || reserving {
            continue;
        }
        let actual = info.data_path(copy);
        if actual.is_none_or(|a| a == path) {
            // ARITH: Java adds longs and wraps.
            total = total.wrapping_add(expected_shard_size(copy, 0, info, round.state()));
        }
    }
    if subtract_leaving {
        for copy in copies.iter().filter(|c| c.relocating()) {
            let actual = info
                .data_path(copy)
                .or_else(|| info.data_path(&copy.cancel_relocation()));
            if actual == Some(path) {
                // ARITH: Java subtracts longs and wraps.
                total = total.wrapping_sub(expected_shard_size(copy, 0, info, round.state()));
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_bytes_past_what_a_long_holds_read_as_the_largest() {
        let usage = Usage {
            disk: DiskUsage {
                total_bytes: 10,
                free_bytes: i64::MIN,
                ..DiskUsage::default()
            },
            relocating: 1,
        };
        assert_eq!(usage.free_bytes(), i64::MAX);
        let usage = Usage {
            disk: DiskUsage {
                total_bytes: 0,
                free_bytes: 5,
                ..DiskUsage::default()
            },
            relocating: 2,
        };
        assert_eq!(usage.free_bytes(), 3);
        assert!((usage.free_percent() - 100.0).abs() < f64::EPSILON);
    }
}
