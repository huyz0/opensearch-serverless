//! How many recoveries each node has coming in and going out.
//!
//! Ported from `RoutingNodes.java` at 3.10.0 (`Recoveries`,
//! `updateRecoveryCounts`, `findAssignedPrimaryIfPeerRecovery` and the
//! `get*Recoveries` reads). The throttling decider reads these.

use std::collections::HashMap;

use oss_stock_cluster_state::routing::recovery::RecoverySource;

use super::RoutingNodes;
use crate::copy::Copy;
use crate::error::AllocationError;
use crate::unassigned::reason;

/// Incoming and outgoing recoveries of one node.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Count {
    /// Copies recovering onto the node.
    pub incoming: i64,
    /// Copies recovering from the node.
    pub outgoing: i64,
}

/// The three tallies Java keeps.
#[derive(Debug, Clone, Default)]
pub struct Recoveries {
    per_node: HashMap<String, Count>,
    initial_replicas: HashMap<String, Count>,
    initial_primaries: HashMap<String, Count>,
}

impl Recoveries {
    /// `getIncomingRecoveries`.
    pub fn incoming(&self, node: &str) -> i64 {
        self.per_node.get(node).map_or(0, |c| c.incoming)
    }

    /// `getOutgoingRecoveries`.
    pub fn outgoing(&self, node: &str) -> i64 {
        self.per_node.get(node).map_or(0, |c| c.outgoing)
    }

    /// `getInitialPrimariesIncomingRecoveries`.
    pub fn initial_primaries_incoming(&self, node: &str) -> i64 {
        self.initial_primaries.get(node).map_or(0, |c| c.incoming)
    }

    /// `getInitialIncomingRecoveries`.
    pub fn initial_incoming(&self, node: &str) -> i64 {
        self.initial_replicas.get(node).map_or(0, |c| c.incoming)
    }

    /// `getInitialOutgoingRecoveries`.
    pub fn initial_outgoing(&self, node: &str) -> i64 {
        self.initial_replicas.get(node).map_or(0, |c| c.outgoing)
    }
}

fn bump(map: &mut HashMap<String, Count>, node: &str, incoming: i64, outgoing: i64) {
    // ALLOC: one entry per node with recoveries.
    let count = map.entry(node.to_owned()).or_default();
    count.incoming = count.incoming.saturating_add(incoming);
    count.outgoing = count.outgoing.saturating_add(outgoing);
}

fn is_peer(copy: &Copy) -> bool {
    matches!(copy.routing.recovery_source, Some(RecoverySource::Peer))
}

impl RoutingNodes {
    /// `getRecoveries`: replicas of a new index count apart.
    fn tally(&mut self, copy: &Copy) -> &mut HashMap<String, Count> {
        let created = copy
            .unassigned_info()
            .is_some_and(|i| i.reason == reason::INDEX_CREATED);
        if created && !copy.primary() {
            &mut self.recoveries.initial_replicas
        } else {
            &mut self.recoveries.per_node
        }
    }

    /// `addRecovery` / `removeRecovery`.
    pub(super) fn recovery(&mut self, copy: &Copy, increment: bool) -> Result<(), AllocationError> {
        let primary = self.assigned_primary_if_peer(copy);
        self.update_recovery_counts(copy, increment, primary.as_ref())
    }

    /// `findAssignedPrimaryIfPeerRecovery`: an active primary, else the
    /// first inactive one, else the last relocation target.
    fn assigned_primary_if_peer(&self, copy: &Copy) -> Option<Copy> {
        if !is_peer(copy) {
            return None;
        }
        let mut primary: Option<&Copy> = None;
        for candidate in self.assigned_copies(&copy.shard) {
            if candidate.primary() {
                if candidate.active() {
                    return Some(candidate.clone());
                }
                if primary.is_none_or(|p| p.relocating_node().is_some()) {
                    primary = Some(candidate);
                }
            }
        }
        primary.cloned()
    }

    /// `updateRecoveryCounts`.
    pub(super) fn update_recovery_counts(
        &mut self,
        copy: &Copy,
        increment: bool,
        primary: Option<&Copy>,
    ) -> Result<(), AllocationError> {
        let how = if increment { 1 } else { -1 };
        let node = copy.node().unwrap_or_default().to_owned();
        if copy.primary() && primary.is_none_or(|p| p.same_allocation(copy)) {
            bump(&mut self.recoveries.initial_primaries, &node, how, 0);
            return Ok(());
        }
        bump(self.tally(copy), &node, how, 0);
        if is_peer(copy) {
            let primary = primary.ok_or_else(|| {
                AllocationError::inconsistent("shard is peer recovering but primary is unassigned")
            })?;
            let from = primary.node().unwrap_or_default().to_owned();
            bump(self.tally(copy), &from, 0, how);
            if !increment
                && copy.primary()
                && let Some(old) = copy.relocating_node().map(str::to_owned)
            {
                // The primary finished relocating: replicas recover from its new node.
                for replica in self.assigned_slots(&copy.shard) {
                    let Some(replica) = self.at(replica).cloned() else {
                        continue;
                    };
                    if !replica.primary() && replica.initializing() && is_peer(&replica) {
                        bump(self.tally(&replica), &old, 0, -1);
                        bump(self.tally(&replica), &node, 0, 1);
                    }
                }
            }
        }
        Ok(())
    }

    /// The tallies recounted from the copies (`assertRecoveriesPerNode`):
    /// for each node of `per_node` and `initial_replicas` together, the
    /// initializing non-primary-or-target copies on it and the peer
    /// recoveries its primaries feed; for `initial_primaries`, its
    /// initializing primaries that are not relocation targets.
    pub fn recount(&self) -> Result<(), String> {
        let mut union: HashMap<String, Count> = self.recoveries.per_node.clone();
        for (node, count) in &self.recoveries.initial_replicas {
            bump(&mut union, node, count.incoming, count.outgoing);
        }
        let non_relocating_primary = |c: &Copy| c.primary() && c.relocating_node().is_none();
        for (node, count) in &self.recoveries.initial_primaries {
            let incoming = self.count_on(node, |c| c.initializing() && non_relocating_primary(c));
            if (incoming, 0) != (count.incoming, count.outgoing) {
                return Err(format!(
                    "initial primaries on [{node}]: {count:?}, recounted {incoming}"
                ));
            }
        }
        for (node, count) in &union {
            let incoming = self.count_on(node, |c| c.initializing() && !non_relocating_primary(c));
            let mut outgoing = 0i64;
            if let Some(routing_node) = self.nodes.get(node) {
                for slot in routing_node.shards.values() {
                    let Some(c) = self.at(*slot) else { continue };
                    if c.primary() && !c.is_relocation_target() {
                        let peers = self
                            .assigned_copies(&c.shard)
                            .into_iter()
                            .filter(|a| a.initializing() && is_peer(a))
                            .count();
                        outgoing =
                            outgoing.saturating_add(i64::try_from(peers).unwrap_or(i64::MAX));
                    }
                }
            }
            if (incoming, outgoing) != (count.incoming, count.outgoing) {
                return Err(format!(
                    "recoveries on [{node}]: {count:?}, recounted in {incoming} out {outgoing}"
                ));
            }
        }
        Ok(())
    }

    fn count_on(&self, node: &str, keep: impl Fn(&Copy) -> bool) -> i64 {
        let Some(routing_node) = self.nodes.get(node) else {
            return 0;
        };
        let n = routing_node
            .shards
            .values()
            .filter_map(|s| self.at(*s))
            .filter(|c| keep(c))
            .count();
        i64::try_from(n).unwrap_or(i64::MAX)
    }
}
