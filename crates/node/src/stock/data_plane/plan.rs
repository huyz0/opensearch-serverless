//! What the data plane does for one applied state: the copies the routing
//! table assigns to this node, set against the copies it holds, the
//! reports it owes the manager and the failures it already sent.
//!
//! As the Java's `IndicesClusterStateService`: a held copy no longer
//! assigned here, or assigned under another allocation id, is closed; a
//! copy assigned here, initializing and not held, is opened; one the table
//! shows active but not held is failed (`failMissingShards`); a held
//! replica the table makes primary is promoted, and a held primary it makes
//! a replica is failed; an open copy the table still shows initializing is
//! reported started with every new state (`updateShard`, as the manager
//! answers a started report before acting on it); a copy that failed is
//! reported failed with every new state until the table drops its
//! allocation id (`failedShardsCache`). A copy held while its index was
//! open is closed and opened again once the index is closed, and the other
//! way, even under the same allocation id: the Java removes an index whose
//! state changed (`removeIndicesAndShards`) before it creates its shards.

use std::collections::HashMap;

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::routing::recovery::RecoverySource;
use oss_stock_cluster_state::routing::shard::{ShardRouting, state};
use oss_stock_wire::shard::{Index, ShardId};

use super::super::placement::is_marked;
use super::super::shard_actions::Copy;
use super::deleted;

/// The failure message of a copy that could not be opened, the Java's.
pub(crate) const OPEN_FAILED: &str = "failed to create shard";
/// The failure message of a copy whose new role could not be applied.
pub(crate) const UPDATE_FAILED: &str = "failed updating shard routing entry";
/// The failure message of a copy the table shows active that is not here.
pub(crate) const MISSING: &str =
    "master marked shard as active, but shard has not been created, mark shard as failed";
/// Why a primary turned replica is failed: the Java's `updateShardState`
/// refuses the demotion.
pub(crate) const DEMOTED: &str = "a primary copy cannot become a replica";
/// Why a relocation onto this node is failed.
pub(crate) const RELOCATION: &str = "a hybrid or ebs copy does not relocate onto a Rust node \
     by peer recovery: the copy moves through the object store";

/// `IndexMetadata.State.CLOSE`'s id.
const CLOSE: u8 = 1;

/// A copy the routing table assigns to this node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Assigned {
    /// The shard.
    pub(crate) shard: ShardId,
    /// The copy, with the index's primary term for the shard.
    pub(crate) copy: Copy,
    /// Whether the table shows it initializing.
    pub(crate) initializing: bool,
    /// Whether it is the target of a relocation onto this node.
    pub(crate) relocation_target: bool,
    /// Why it recovers, in the words a started report uses.
    pub(crate) recovery: &'static str,
    /// Whether the state holds its index closed.
    pub(crate) closed: bool,
}

/// A failure owed to the manager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Failure {
    /// The Java's message for the case.
    pub(crate) message: std::borrow::Cow<'static, str>,
    /// The reason carried as the report's exception, if any.
    pub(crate) reason: Option<String>,
}

impl Failure {
    /// A failure with `message` and `reason`.
    pub(crate) fn new(message: &'static str, reason: Option<String>) -> Self {
        Self {
            message: std::borrow::Cow::Borrowed(message),
            reason,
        }
    }

    /// A copy that failed while open, in Java's words
    /// (`IndicesClusterStateService.FailedShardHandler`).
    pub(crate) fn while_open(reason: String) -> Self {
        Self {
            // ALLOC: one message a copy failed while open.
            message: std::borrow::Cow::Owned(format!("shard failure, reason [{reason}]")),
            reason: Some(reason),
        }
    }
}

/// One thing to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// Close the copy held of a shard.
    Close(ShardId),
    /// Let go of the copy held of a shard whose index the state deleted
    /// (gone from the metadata, its uuid in the graveyard), publishing
    /// nothing.
    Drop(ShardId),
    /// Open a copy.
    Open(Assigned),
    /// Make the held replica the primary.
    Promote(Assigned),
    /// Report the open copy started.
    Started(Assigned),
    /// Fail the copy and report it, or report a failure again.
    Fail(Assigned, Failure),
}

/// A copy held here.
#[derive(Debug, Clone)]
struct Held {
    assigned: Assigned,
    /// The state version it was last reported started with.
    reported: Option<i64>,
}

/// A copy that failed here.
#[derive(Debug, Clone)]
struct Failed {
    assigned: Assigned,
    failure: Failure,
    /// The state version it was last reported with.
    reported: Option<i64>,
}

/// The copies held and failed here: held by index uuid and shard number,
/// failed by shard, each with the allocation id that failed. An
/// allocation id names a copy only within its shard: a restore takes the
/// in-sync ids of the snapshot's index, so indices restored from one
/// source share them.
#[derive(Debug, Default)]
pub(crate) struct Ledger {
    held: HashMap<String, HashMap<i32, Held>>,
    failed: HashMap<ShardId, Failed>,
}

impl Ledger {
    /// The copy held of `shard`, if any. Allocates nothing but the copy.
    pub(crate) fn copy(&self, shard: &ShardId) -> Option<Copy> {
        self.find(shard)
            .filter(|held| held.assigned.shard.index.name == shard.index.name)
            // ALLOC: the copy's allocation id, a shard request.
            .map(|held| held.assigned.copy.clone())
    }

    fn find(&self, shard: &ShardId) -> Option<&Held> {
        self.held
            .get(shard.index.uuid.as_str())
            .and_then(|shards| shards.get(&shard.id))
    }

    fn find_mut(&mut self, shard: &ShardId) -> Option<&mut Held> {
        self.held
            .get_mut(shard.index.uuid.as_str())
            .and_then(|shards| shards.get_mut(&shard.id))
    }

    /// The shards held here.
    pub(crate) fn held(&self) -> impl Iterator<Item = &Assigned> {
        self.held
            .values()
            .flat_map(|shards| shards.values().map(|held| &held.assigned))
    }

    /// The steps `state` asks of the node `local`. Forgets failures whose
    /// copy (shard and allocation id) the table no longer assigns here, and
    /// takes each held copy's primary term and initializing flag from the table. Reports
    /// go to the state's manager: with none, none is owed.
    pub(crate) fn plan(&mut self, state: &ClusterState, local: &str) -> Vec<Step> {
        let manager = state.nodes.cluster_manager.is_some();
        let version = Some(state.version);
        let assigned = assigned_to(state, local);
        // ALLOC: one step a copy assigned or held here.
        let mut steps = Vec::new();
        for held in self.held() {
            let kept = assigned.iter().any(|a| {
                a.shard == held.shard
                    && a.copy.allocation_id == held.copy.allocation_id
                    && a.closed == held.closed
            });
            if !kept {
                // ALLOC: the shard id, a copy closed.
                let shard = held.shard.clone();
                steps.push(if deleted::deleted(state, &shard.index.uuid) {
                    Step::Drop(shard)
                } else {
                    Step::Close(shard)
                });
            }
        }
        self.failed.retain(|shard, failed| {
            assigned.iter().any(|a| {
                a.shard == *shard && a.copy.allocation_id == failed.assigned.copy.allocation_id
            })
        });
        for a in assigned {
            let failed = self
                .failed
                .get(&a.shard)
                .filter(|f| f.assigned.copy.allocation_id == a.copy.allocation_id);
            if let Some(failed) = failed {
                if manager && failed.reported != version {
                    // ALLOC: a failure owed again, once a state.
                    steps.push(Step::Fail(failed.assigned.clone(), failed.failure.clone()));
                }
                continue;
            }
            let allocation = a.copy.allocation_id.as_str();
            let Some(held) = self.find_mut(&a.shard).filter(|h| {
                h.assigned.copy.allocation_id == allocation && h.assigned.closed == a.closed
            }) else {
                let stock = state
                    .metadata
                    .indices
                    .get(&a.shard.index.name)
                    .is_some_and(|index| !is_marked(&index.settings));
                steps.push(match (a.initializing, a.relocation_target) {
                    (true, false) => Step::Open(a),
                    // A stock copy relocates by peer recovery.
                    (true, true) if stock => Step::Open(a),
                    // ALLOC: the reason, a relocation refused.
                    (true, true) => {
                        Step::Fail(a, Failure::new(OPEN_FAILED, Some(RELOCATION.to_owned())))
                    }
                    (false, _) => Step::Fail(a, Failure::new(MISSING, None)),
                });
                continue;
            };
            if a.copy.primary && !held.assigned.copy.primary {
                steps.push(Step::Promote(a));
                continue;
            }
            if !a.copy.primary && held.assigned.copy.primary {
                // ALLOC: the reason, a demoted copy.
                steps.push(Step::Fail(
                    a,
                    Failure::new(UPDATE_FAILED, Some(DEMOTED.to_owned())),
                ));
                continue;
            }
            held.assigned.copy.primary_term = a.copy.primary_term;
            held.assigned.initializing = a.initializing;
            if a.initializing && manager && held.reported != version {
                steps.push(Step::Started(a));
            }
        }
        steps
    }

    /// Records `assigned` open (or promoted) here.
    pub(crate) fn opened(&mut self, assigned: Assigned) {
        let reported = self
            .find(&assigned.shard)
            .filter(|h| h.assigned.copy.allocation_id == assigned.copy.allocation_id)
            .and_then(|h| h.reported);
        self.held
            // ALLOC: the index uuid, once an index held here.
            .entry(assigned.shard.index.uuid.clone())
            .or_default()
            .insert(assigned.shard.id, Held { assigned, reported });
    }

    /// Records the copy of `shard` closed.
    pub(crate) fn closed(&mut self, shard: &ShardId) {
        if let Some(shards) = self.held.get_mut(shard.index.uuid.as_str()) {
            shards.remove(&shard.id);
            if shards.is_empty() {
                self.held.remove(shard.index.uuid.as_str());
            }
        }
    }

    /// Records `assigned` failed with `failure`; a copy held is dropped.
    pub(crate) fn failed(&mut self, assigned: Assigned, failure: Failure) {
        self.closed(&assigned.shard);
        let reported = self
            .failed
            .get(&assigned.shard)
            .filter(|f| f.assigned.copy.allocation_id == assigned.copy.allocation_id)
            .and_then(|f| f.reported);
        self.failed.insert(
            // ALLOC: the shard id, a copy failed.
            assigned.shard.clone(),
            Failed {
                assigned,
                failure,
                reported,
            },
        );
    }

    /// Records the copy with `allocation_id` reported started with the
    /// state at `version`.
    pub(crate) fn reported_started(&mut self, shard: &ShardId, allocation_id: &str, version: i64) {
        if let Some(held) = self
            .find_mut(shard)
            .filter(|h| h.assigned.copy.allocation_id == allocation_id)
        {
            held.reported = Some(version);
        }
    }

    /// Records the failure of `shard`'s copy `allocation_id` reported with
    /// the state at `version`.
    pub(crate) fn reported_failed(&mut self, shard: &ShardId, allocation_id: &str, version: i64) {
        if let Some(failed) = self
            .failed
            .get_mut(shard)
            .filter(|f| f.assigned.copy.allocation_id == allocation_id)
        {
            failed.reported = Some(version);
        }
    }
}

/// The copies `state` assigns to `local`, each with its primary term: the
/// copies on it, and the targets of relocations onto it, which the wire's
/// routing table carries only as their source's `relocating_node_id`.
fn assigned_to(state: &ClusterState, local: &str) -> Vec<Assigned> {
    // ALLOC: one entry a copy assigned here, bounded by the routing table.
    let mut out = Vec::new();
    for (name, index) in state.routing_table.indices.iter() {
        let metadata = state.metadata.indices.get(name);
        let terms = metadata.map(|m| &m.primary_terms);
        let closed = metadata.is_some_and(|m| m.state == CLOSE);
        for (number, shard) in index.shards.iter() {
            for copy in &shard.shards {
                let Some(allocation) = &copy.allocation_id else {
                    continue;
                };
                let (id, initializing, target) = if copy.current_node_id.as_deref() == Some(local) {
                    (
                        allocation.id.as_str(),
                        copy.state == state::INITIALIZING,
                        false,
                    )
                } else if copy.relocating_node_id.as_deref() == Some(local)
                    && copy.state == state::RELOCATING
                    && let Some(target) = &allocation.relocation_id
                {
                    (target.as_str(), true, true)
                } else {
                    continue;
                };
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
                        allocation_id: id.to_owned(),
                        primary: copy.primary,
                        primary_term: terms.and_then(|t| t.get(number).copied()).unwrap_or(0),
                    },
                    initializing,
                    relocation_target: target,
                    recovery: if target {
                        "peer recovery"
                    } else {
                        recovery(copy)
                    },
                    closed,
                });
            }
        }
    }
    out
}

/// `RecoverySource.toString` for an initializing copy, without the
/// details some sources add.
fn recovery(copy: &ShardRouting) -> &'static str {
    match &copy.recovery_source {
        Some(RecoverySource::EmptyStore) => "new shard recovery",
        Some(RecoverySource::ExistingStore { .. }) => "existing store recovery",
        Some(RecoverySource::Peer) => "peer recovery",
        Some(RecoverySource::Snapshot(_)) => "snapshot recovery",
        Some(RecoverySource::LocalShards) => "local shards recovery",
        Some(RecoverySource::RemoteStore { .. }) => "remote store recovery",
        Some(RecoverySource::InPlaceSplitShard) => "in-place shard split",
        None => "recovery",
    }
}
