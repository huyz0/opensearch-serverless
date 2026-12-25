//! What the data plane does for one applied state: the copies the routing
//! table assigns to this node, set against the copies it holds, the
//! reports it owes the manager and the failures it already sent.
//!
//! As the Java's `IndicesClusterStateService`: a copy assigned here and not
//! held is opened; a held copy no longer assigned here, or assigned under
//! another allocation id, is closed; a held replica the table makes primary
//! is promoted; an open copy the table still shows initializing is
//! reported started to each manager in turn; a copy that failed is
//! reported failed, again to a new manager, until the table drops its
//! allocation id (`failedShardsCache`).

use std::collections::HashMap;

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::routing::recovery::RecoverySource;
use oss_stock_cluster_state::routing::shard::{ShardRouting, state};
use oss_stock_wire::shard::{Index, ShardId};

use super::super::shard_actions::Copy;

/// A copy the routing table assigns to this node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Assigned {
    /// The shard.
    pub(crate) shard: ShardId,
    /// The copy, with the index's primary term for the shard.
    pub(crate) copy: Copy,
    /// Whether the table shows it initializing.
    pub(crate) initializing: bool,
    /// Why it recovers, in the words a started report uses.
    pub(crate) recovery: &'static str,
}

/// One thing to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// Close the copy held of a shard.
    Close(ShardId),
    /// Open a copy.
    Open(Assigned),
    /// Make the held replica the primary.
    Promote(Assigned),
    /// Report the open copy started.
    Started(Assigned),
    /// Report the copy failed, for the reason given when it failed.
    Fail(Assigned, String),
}

/// A copy held here.
#[derive(Debug, Clone)]
struct Held {
    assigned: Assigned,
    /// The manager last told it started.
    started_to: Option<String>,
}

/// A copy that failed here.
#[derive(Debug, Clone)]
struct Failed {
    assigned: Assigned,
    reason: String,
    /// The manager last told.
    sent_to: Option<String>,
}

/// The copies held and failed here, by shard.
#[derive(Debug, Default)]
pub(crate) struct Ledger {
    held: HashMap<(String, i32), Held>,
    failed: HashMap<String, Failed>,
}

fn key(shard: &ShardId) -> (String, i32) {
    // ALLOC: one key a held or failed copy, bounded by the shards assigned here.
    (shard.index.uuid.clone(), shard.id)
}

impl Ledger {
    /// The copy held of `shard`, if any.
    pub(crate) fn copy(&self, shard: &ShardId) -> Option<Copy> {
        self.held
            .get(&(shard.index.uuid.clone(), shard.id))
            .filter(|held| held.assigned.shard.index.name == shard.index.name)
            .map(|held| held.assigned.copy.clone())
    }

    /// The shards held here.
    pub(crate) fn held(&self) -> impl Iterator<Item = &Assigned> {
        self.held.values().map(|held| &held.assigned)
    }

    /// The steps `state` asks of the node `local`, and forgets failures
    /// whose allocation id the table no longer holds. Reports go to the
    /// state's manager: with none, none is owed.
    pub(crate) fn plan(&mut self, state: &ClusterState, local: &str) -> Vec<Step> {
        let manager = state.nodes.cluster_manager.as_deref();
        let assigned = assigned_to(state, local);
        // ALLOC: one step a copy assigned or held here.
        let mut steps = Vec::new();
        for (at, held) in &self.held {
            let kept = assigned.iter().any(|a| {
                key(&a.shard) == *at && a.copy.allocation_id == held.assigned.copy.allocation_id
            });
            if !kept {
                steps.push(Step::Close(held.assigned.shard.clone()));
            }
        }
        self.failed
            .retain(|id, _| assigned.iter().any(|a| a.copy.allocation_id == *id));
        for a in assigned {
            if let Some(failed) = self.failed.get(&a.copy.allocation_id) {
                if manager.is_some() && failed.sent_to.as_deref() != manager {
                    steps.push(Step::Fail(failed.assigned.clone(), failed.reason.clone()));
                }
                continue;
            }
            let held = self
                .held
                .get(&key(&a.shard))
                .filter(|h| h.assigned.copy.allocation_id == a.copy.allocation_id);
            match held {
                None => steps.push(Step::Open(a)),
                Some(held) if a.copy.primary && !held.assigned.copy.primary => {
                    steps.push(Step::Promote(a));
                }
                Some(held) => {
                    if a.initializing && manager.is_some() && held.started_to.as_deref() != manager
                    {
                        steps.push(Step::Started(a));
                    }
                }
            }
        }
        steps
    }

    /// Records `assigned` open (or promoted) here.
    pub(crate) fn opened(&mut self, assigned: Assigned) {
        let started_to = self
            .held
            .get(&key(&assigned.shard))
            .filter(|h| h.assigned.copy.allocation_id == assigned.copy.allocation_id)
            .and_then(|h| h.started_to.clone());
        self.held.insert(
            key(&assigned.shard),
            Held {
                assigned,
                started_to,
            },
        );
    }

    /// Records the copy of `shard` closed.
    pub(crate) fn closed(&mut self, shard: &ShardId) {
        self.held.remove(&key(shard));
    }

    /// Records `assigned` failed for `reason`; a copy held is dropped.
    pub(crate) fn failed(&mut self, assigned: Assigned, reason: String) {
        self.held.remove(&key(&assigned.shard));
        self.failed.insert(
            assigned.copy.allocation_id.clone(),
            Failed {
                assigned,
                reason,
                sent_to: None,
            },
        );
    }

    /// Records the copy with `allocation_id` reported started to `manager`.
    pub(crate) fn reported_started(&mut self, shard: &ShardId, allocation_id: &str, manager: &str) {
        if let Some(held) = self
            .held
            .get_mut(&key(shard))
            .filter(|h| h.assigned.copy.allocation_id == allocation_id)
        {
            // ALLOC: one manager id a report.
            held.started_to = Some(manager.to_owned());
        }
    }

    /// Records the failure of `allocation_id` reported to `manager`.
    pub(crate) fn reported_failed(&mut self, allocation_id: &str, manager: &str) {
        if let Some(failed) = self.failed.get_mut(allocation_id) {
            // ALLOC: one manager id a report.
            failed.sent_to = Some(manager.to_owned());
        }
    }
}

/// The copies `state` assigns to `local`, each with its primary term.
fn assigned_to(state: &ClusterState, local: &str) -> Vec<Assigned> {
    // ALLOC: one entry a copy assigned here, bounded by the routing table.
    let mut out = Vec::new();
    for (name, index) in state.routing_table.indices.iter() {
        let terms = state.metadata.indices.get(name).map(|m| &m.primary_terms);
        for (number, shard) in index.shards.iter() {
            for copy in &shard.shards {
                if copy.current_node_id.as_deref() != Some(local) {
                    continue;
                }
                let Some(allocation) = &copy.allocation_id else {
                    continue;
                };
                // A relocation's target is the copy initializing with the
                // relocation's id: this node is the source when it holds
                // the copy relocating.
                let initializing = copy.state == state::INITIALIZING;
                out.push(Assigned {
                    shard: ShardId {
                        // ALLOC: the index name and uuid, a copy assigned here.
                        index: Index {
                            name: index.index.name.clone(),
                            uuid: index.index.uuid.clone(),
                        },
                        id: *number,
                    },
                    copy: Copy {
                        // ALLOC: the allocation id, a copy assigned here.
                        allocation_id: allocation.id.clone(),
                        primary: copy.primary,
                        primary_term: terms.and_then(|t| t.get(number).copied()).unwrap_or(0),
                    },
                    initializing,
                    recovery: recovery(copy),
                });
            }
        }
    }
    out
}

/// `RecoverySource.toString` for an initializing copy.
fn recovery(copy: &ShardRouting) -> &'static str {
    match &copy.recovery_source {
        Some(RecoverySource::EmptyStore) => "new shard recovery",
        Some(RecoverySource::ExistingStore { .. }) => "existing store recovery",
        Some(RecoverySource::Peer) => "peer recovery",
        Some(RecoverySource::Snapshot(_)) => "snapshot recovery",
        Some(RecoverySource::LocalShards) => "local shards recovery",
        Some(RecoverySource::RemoteStore { .. }) => "remote store recovery",
        Some(RecoverySource::InPlaceSplitShard) => "in-place split shard recovery",
        None => "recovery",
    }
}
