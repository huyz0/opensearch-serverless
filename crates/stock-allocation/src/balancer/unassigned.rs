//! Placing the unassigned copies (`allocateUnassigned`,
//! `decideAllocateUnassigned`): primaries first, then by index priority,
//! each on the lightest node the deciders take it on; a replica that
//! finds no node keeps its identical siblings from trying.

use std::cmp::Ordering;
use std::collections::HashMap;

use oss_stock_cluster_state::routing::recovery::RecoverySource;

use super::{Local, Tools, local};
use crate::allocation::RoutingAllocation;
use crate::cluster_info::expected_shard_size;
use crate::copy::Copy;
use crate::copy::UNAVAILABLE_SIZE;
use crate::decision::Kind;
use crate::error::AllocationError;
use crate::unassigned::status;

/// Where `decideAllocateUnassigned` put a copy.
enum Placement {
    /// On this model node.
    Yes(usize),
    /// Throttled; the model counts it on this node.
    Throttled(usize),
    /// Nowhere.
    No,
}

/// What `PriorityComparator` reads of an index.
pub(crate) struct Priority {
    system: bool,
    priority: i32,
    created: i64,
}

impl Local<'_> {
    /// `allocateUnassigned`.
    pub(super) fn allocate_unassigned(
        &mut self,
        round: &mut RoutingAllocation<'_>,
        tools: &mut Tools<'_>,
    ) -> Result<(), AllocationError> {
        if round.routing_nodes().unassigned().is_empty() {
            return Ok(());
        }
        let drained = round.routing_nodes_mut().drain_unassigned();
        // ALLOC: the unassigned copies, bounded by the routing table.
        let mut primary = Vec::with_capacity(drained.len());
        for copy in drained {
            if local(round, &copy)? {
                primary.push(copy);
            } else {
                round.routing_nodes_mut().push_unassigned(copy);
            }
        }
        let priorities = priorities(round, &primary)?;
        let compare = |a: &Copy, b: &Copy| order(a, b, &priorities);
        primary.sort_by(compare);
        // ALLOC: at most one entry per unassigned copy.
        // ALLOC: at most the unassigned copies.
        let mut secondary: Vec<Copy> = Vec::with_capacity(primary.len());
        while !primary.is_empty() {
            let mut i = 0;
            while i < primary.len() {
                let copy = primary[i].clone();
                let placement = self.decide_unassigned(round, &copy)?;
                match placement {
                    Placement::Yes(at) => {
                        let id = self.nodes[at].id.clone();
                        let size = expected_shard_size(
                            &copy,
                            UNAVAILABLE_SIZE,
                            round.cluster_info(),
                            round.state(),
                        );
                        let slot = round.routing_nodes_mut().initialize_shard(
                            &copy,
                            &id,
                            None,
                            size,
                            tools.changes,
                            tools.ids,
                        )?;
                        let placed = round.routing_nodes().at(slot).cloned().ok_or_else(|| {
                            AllocationError::inconsistent("an initialized slot is empty")
                        })?;
                        self.nodes[at].add(placed, Some(slot));
                        self.total = self.total.saturating_add(1);
                        if !copy.primary() {
                            while i.saturating_add(1) < primary.len()
                                && compare(&primary[i], &primary[i.saturating_add(1)]).is_eq()
                            {
                                i = i.saturating_add(1);
                                secondary.push(primary[i].clone());
                            }
                        }
                    }
                    Placement::Throttled(_) | Placement::No => {
                        let status = if let Placement::Throttled(at) = placement {
                            let id = self.nodes[at].id.clone();
                            let size = expected_shard_size(
                                &copy,
                                UNAVAILABLE_SIZE,
                                round.cluster_info(),
                                round.state(),
                            );
                            let counted = copy.initialize(&id, None, String::new(), size);
                            self.nodes[at].add(counted, None);
                            self.total = self.total.saturating_add(1);
                            status::DECIDERS_THROTTLED
                        } else {
                            status::DECIDERS_NO
                        };
                        round
                            .routing_nodes_mut()
                            .ignore_shard(copy.clone(), status, tools.changes);
                        if !copy.primary() {
                            while i.saturating_add(1) < primary.len()
                                && compare(&primary[i], &primary[i.saturating_add(1)]).is_eq()
                            {
                                i = i.saturating_add(1);
                                round.routing_nodes_mut().ignore_shard(
                                    primary[i].clone(),
                                    status,
                                    tools.changes,
                                );
                            }
                        }
                    }
                }
                i = i.saturating_add(1);
            }
            std::mem::swap(&mut primary, &mut secondary);
            secondary.clear();
        }
        Ok(())
    }

    /// `decideAllocateUnassigned` without explanations: the lightest node
    /// that takes the copy, ties going to the node whose highest primary
    /// of the index sits on the same side of the copy's shard number.
    fn decide_unassigned(
        &self,
        round: &RoutingAllocation<'_>,
        copy: &Copy,
    ) -> Result<Placement, AllocationError> {
        let shard_level = self.deciders.can_allocate(copy, round)?;
        if shard_level.kind() == Kind::No {
            return Ok(Placement::No);
        }
        let index = &copy.shard.index.name;
        let throttle_is_no = self.settings.ignore_throttle_in_restore
            && copy.primary()
            && matches!(
                copy.routing.recovery_source,
                Some(RecoverySource::RemoteStore { .. })
            );
        let mut min_weight = f32::INFINITY;
        let mut best: Option<(usize, Kind)> = None;
        for (at, node) in self.nodes.iter().enumerate() {
            let weight = self.weights.allocation(self, node, index);
            if weight > min_weight {
                continue;
            }
            let routing = round
                .routing_nodes()
                .node(&node.id)
                .ok_or_else(|| AllocationError::inconsistent(format!("no node [{}]", node.id)))?;
            let kind = self.deciders.can_allocate_on(copy, routing, round)?.kind();
            if !(kind == Kind::Yes || (kind == Kind::Throttle && !throttle_is_no)) {
                continue;
            }
            let better = match best {
                Some((min_at, min_kind)) if weight == min_weight => {
                    if kind == min_kind {
                        let shard = copy.shard.id;
                        let high = node.highest_primary(index);
                        let min_high = self.nodes[min_at].highest_primary(index);
                        (((high > shard && min_high > shard) || (high < shard && min_high < shard))
                            && high < min_high)
                            || (high > shard && min_high < shard)
                    } else {
                        kind == Kind::Yes
                    }
                }
                _ => weight < min_weight,
            };
            if better {
                min_weight = weight;
                best = Some((at, kind));
            }
        }
        Ok(match best {
            Some((at, Kind::Yes)) => Placement::Yes(at),
            Some((at, _)) => Placement::Throttled(at),
            None => Placement::No,
        })
    }
}

/// The balancer's order of unassigned copies: primaries first; within
/// an index, copies that serve searches last, then by shard number;
/// across indices, `PriorityComparator`.
fn order(a: &Copy, b: &Copy, priorities: &HashMap<String, Priority>) -> Ordering {
    if a.primary() != b.primary() {
        return if a.primary() {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    let (an, bn) = (&a.shard.index.name, &b.shard.index.name);
    if an == bn {
        if a.search_only() != b.search_only() {
            return if a.search_only() {
                Ordering::Greater
            } else {
                Ordering::Less
            };
        }
        return a.shard.id.cmp(&b.shard.id);
    }
    match priority_cmp(a, b, priorities) {
        Ordering::Equal => java_cmp(an, bn),
        other => other,
    }
}

/// `PriorityComparator`: copies of one index are equal; otherwise system
/// indices first, then higher `index.priority`, then newer, then by name
/// from the end of the alphabet.
pub(crate) fn priority_cmp(a: &Copy, b: &Copy, priorities: &HashMap<String, Priority>) -> Ordering {
    let (an, bn) = (&a.shard.index.name, &b.shard.index.name);
    if an == bn {
        return Ordering::Equal;
    }
    let (Some(pa), Some(pb)) = (priorities.get(an), priorities.get(bn)) else {
        return Ordering::Equal;
    };
    pb.system
        .cmp(&pa.system)
        .then(pb.priority.cmp(&pa.priority))
        .then(pb.created.cmp(&pa.created))
        .then_with(|| java_cmp(bn, an))
}

/// `String.compareTo`: by UTF-16 code units.
pub(crate) fn java_cmp(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// The priority of every index among `copies`, read once.
pub(crate) fn priorities(
    round: &RoutingAllocation<'_>,
    copies: &[Copy],
) -> Result<HashMap<String, Priority>, AllocationError> {
    let mut out = HashMap::new();
    for copy in copies {
        if out.contains_key(&copy.shard.index.name) {
            continue;
        }
        let index = round.index(&copy.shard)?;
        let priority =
            crate::deciders::setting::int_at_least(&index.settings, "index.priority", 1, 0)?;
        let created = match index.settings.get("index.creation_date") {
            None => -1,
            Some(v) => v.parse::<i64>().map_err(|_| {
                AllocationError::setting(
                    "index.creation_date",
                    format!("Failed to parse long setting [index.creation_date] with value [{v}]"),
                )
            })?,
        };
        // ALLOC: one entry per index with unassigned copies.
        out.insert(
            copy.shard.index.name.clone(),
            Priority {
                system: index.system,
                priority,
                created,
            },
        );
    }
    Ok(out)
}
