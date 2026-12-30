//! A stock primary held here keeping its copies' retention leases, as
//! Java's `IndexShard.syncRetentionLeases` does every thirty seconds
//! (`index.soft_deletes.retention_lease.sync_interval`, which Java
//! registers only in its tests):
//!
//! - the tracker brought to the committed cluster state first, as Java's
//!   applies each state before any pass sees it;
//! - on the first pass after it starts leading, a lease for any tracked
//!   copy missing one (`createMissingPeerRecoveryRetentionLeases`, which
//!   Java's `ensurePeerRecoveryRetentionLeasesExist` runs on activation;
//!   a no-op unless the tracker lacks some). Where that write fails, the
//!   next pass finds the leases made and syncs them in the background,
//!   where Java would not try again;
//! - the copies' peer-recovery leases renewed once one is half expired or
//!   behind its copy's global checkpoint, and leases past
//!   `index.soft_deletes.retention_lease.period` dropped;
//! - the set persisted on the primary, then sent to every copy: as a
//!   `RetentionLeaseSyncAction` when a lease was added or dropped, a write
//!   whose refusal fails the copy (`WriteActionReplicasProxy`), else as a
//!   `RetentionLeaseBackgroundSyncAction`, which fails none.
//!
//! The pass runs under a primary operation permit, so no relocation
//! hand-off overlaps it and a relocated primary syncs nothing. The safe
//! commit's document count, which bounds how far back a gone copy's lease
//! is worth keeping, is the copy's live documents now: the safe commit's
//! own count is not kept, so after deletes a gone copy's lease may expire
//! sooner than Java's would.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use oss_stock_cluster_state::ClusterState;
use oss_stock_engine::engine::LocalShard;
use oss_stock_engine::seqno::{
    MissingLeases, RetentionLeases, SafeCommitInfo, TrackerError, TrackerSettings,
};
use oss_stock_wire::bulk::{
    Concrete, RefreshPolicy, ReplicaCheckpoints, ReplicationHeader, Target,
};
use oss_stock_wire::common::TimeValue;
use oss_stock_wire::replication::actions::{
    RETENTION_LEASE_BACKGROUND_SYNC_REPLICA, RETENTION_LEASE_SYNC_REPLICA,
};
use oss_stock_wire::replication::{RetentionLeaseBackgroundSyncRequest, RetentionLeaseSyncRequest};
use oss_stock_wire::shard::ShardId;
use oss_transport::stream::{Output, TaskId};

use super::super::data_plane::time_value;
use super::super::placement::UUID;
use super::lease_state;
use super::primary_group::Group;
use super::primary_writes::Report;
use super::shards::{StockShards, lock};
use super::slot::Slot;

/// How often a primary syncs its leases.
pub(super) const SYNC_INTERVAL: Duration = Duration::from_secs(30);
/// How long a copy's answer is waited for: one interval.
const COPY_DEADLINE: Duration = Duration::from_secs(30);
/// `index.soft_deletes.retention_lease.period`.
const PERIOD: &str = "index.soft_deletes.retention_lease.period";
/// `index.recovery.file_based_threshold`.
const FILE_BASED_THRESHOLD: &str = "index.recovery.file_based_threshold";
/// The largest replica phase written: a lease is under a hundred bytes and
/// a shard holds one a copy, besides a few its users add.
const MAX_FRAME: usize = 1 << 20;
/// A lease sync's report: its replica phase, marked stale, as a write's.
const LEASE_REPORT: Report = Report {
    action: RETENTION_LEASE_SYNC_REPLICA,
    mark_as_stale: true,
};

/// The tracker's settings of `shard`'s index in `state`, each default when
/// unset or unreadable.
pub(super) fn tracker_settings(state: &ClusterState, shard: &ShardId) -> TrackerSettings {
    let defaults = TrackerSettings::default();
    let Some(settings) = state
        .metadata
        .indices
        .get(&shard.index.name)
        .filter(|m| m.settings.get(UUID) == Some(shard.index.uuid.as_str()))
        .map(|m| &m.settings)
    else {
        return defaults;
    };
    let period = settings
        .get(PERIOD)
        .and_then(time_value)
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(defaults.retention_lease_millis);
    let threshold = settings
        .get(FILE_BASED_THRESHOLD)
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|t| *t >= 0.0)
        .unwrap_or(defaults.file_based_recovery_threshold);
    TrackerSettings {
        retention_lease_millis: period,
        file_based_recovery_threshold: threshold,
        ..defaults
    }
}

/// Why a lease change was not written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum LeaseWrite {
    /// The copy is not a primary taking operations here: a recovery asks
    /// again later.
    Blocked,
    /// The change, its persisting or its sync failed: why.
    Failed(String),
}

/// What a pass sends.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum LeaseSync {
    /// A lease was added or dropped: a write; `missing` when it carries the
    /// leases created for copies missing one.
    Write {
        leases: RetentionLeases,
        missing: bool,
    },
    /// Nothing changed but renewals: the background sync.
    Background(RetentionLeases),
}

impl LeaseSync {
    /// The leases sent.
    fn leases(&self) -> &RetentionLeases {
        match self {
            Self::Write { leases, .. } | Self::Background(leases) => leases,
        }
    }
}

/// One pass over a primary's leases at `now_millis`: what to send, or
/// nothing for a copy not leading in primary mode.
pub(super) fn pass(
    (engine, group): (&LocalShard<'_>, &mut Group),
    (shard, state): (&ShardId, Option<&ClusterState>),
    now_millis: i64,
) -> Option<LeaseSync> {
    if let Some(state) = state {
        group.follow(state, shard);
    }
    if !group.is_primary_mode() || group.is_relocated() || group.is_handing_off() {
        return None;
    }
    let tracker = group.tracker_mut();
    if !tracker.created_missing_retention_leases() {
        match tracker.create_missing_peer_recovery_retention_leases(now_millis) {
            Ok(MissingLeases::Sync(Some(leases))) => {
                return Some(LeaseSync::Write {
                    leases,
                    missing: true,
                });
            }
            Ok(MissingLeases::Sync(None)) => {
                tracker.on_missing_peer_recovery_retention_leases_created()
            }
            Ok(MissingLeases::None) => {}
            // As Java's listener logs it: the next pass tries again.
            Err(e) => oss_obs::warn!(
                "stock primary did not create missing retention leases",
                index = shard.index.name.as_str(),
                shard = shard.id,
                why = e.to_string().as_str()
            ),
        }
    }
    tracker.renew_peer_recovery_retention_leases(now_millis);
    let safe = SafeCommitInfo {
        local_checkpoint: engine.safe_commit_local_checkpoint(),
        doc_count: engine
            .shard()
            .live_docs()
            .map_or(0, |n| i64::try_from(n).unwrap_or(i64::MAX)),
    };
    Some(match tracker.expire_retention_leases(now_millis, safe) {
        Some(leases) => LeaseSync::Write {
            leases,
            missing: false,
        },
        // ALLOC: the leases, once a primary's pass.
        None => LeaseSync::Background(tracker.retention_leases().clone()),
    })
}

/// The primary phase: the primary's `leases` persisted before any copy
/// hears of them; whether they were.
fn persist_primary(held: &mut Slot, shard: &ShardId, leases: RetentionLeases) -> bool {
    held.leases.take(leases);
    let Err(e) = lease_state::persist(held, shard) else {
        return true;
    };
    oss_obs::warn!(
        "stock retention lease sync failed",
        index = shard.index.name.as_str(),
        shard = shard.id,
        why = e.message.as_deref().unwrap_or("")
    );
    false
}

/// The replication fields of a lease sync of `shard`: no active shard
/// waited for, as Java's lease sync requests ask.
fn header(shard: &ShardId) -> ReplicationHeader {
    ReplicationHeader {
        parent: TaskId::EMPTY,
        target: Target::Full {
            // ALLOC: the shard id and index name, once a sync.
            shard: Some(shard.clone()),
            index: shard.index.name.clone(),
        },
        wait_for_active_shards: 0,
        timeout: TimeValue::millis(60_000),
        routed_version: 0,
    }
}

/// The replica phase of `request` for the copy `allocation_id`.
fn phase<R>(
    allocation_id: &str,
    primary_term: i64,
    replica: Option<ReplicaCheckpoints>,
    request: R,
) -> Concrete<R> {
    Concrete {
        // ALLOC: the copy's id, once a phase.
        target_allocation_id: allocation_id.to_owned(),
        primary_term,
        replica,
        request,
    }
}

impl StockShards {
    /// Syncs the leases of the primary of `shard` held here, under a
    /// primary operation permit; whether it ran.
    pub(super) fn sync_retention_leases(&self, shard: &ShardId, now_millis: i64) -> bool {
        let permit = self.primary_permit(shard);
        if let Some(slot) = self.slot(shard) {
            lock(&slot).upkeep.lease_queued = false;
        }
        let Ok(Some(_permit)) = permit else {
            return false;
        };
        let Some(slot) = self.slot(shard) else {
            return false;
        };
        let state = self.recoveries.committed.get();
        let sync = {
            let mut held = lock(&slot);
            let Some(sync) = held
                .with_primary(|engine, group| {
                    pass((engine, group), (shard, state.as_deref()), now_millis)
                })
                .flatten()
            else {
                return false;
            };
            // ALLOC: the leases, once a primary's pass.
            if !persist_primary(&mut held, shard, sync.leases().clone()) {
                return false;
            }
            sync
        };
        let synced = self.send_leases(shard, &sync);
        if synced && matches!(sync, LeaseSync::Write { missing: true, .. }) {
            lock(&slot).with_primary(|_, group| {
                group
                    .tracker_mut()
                    .on_missing_peer_recovery_retention_leases_created();
            });
        }
        true
    }

    /// Changes the leases of the primary of `shard` held in `slot` by
    /// `change` under a primary operation permit, as Java's
    /// `RunUnderPrimaryPermit`, then persists and writes them to its
    /// copies, as the `RetentionLeaseSyncAction` Java's tracker starts on a
    /// lease added or removed. `change` answers the new set, or none when
    /// nothing changed.
    ///
    /// # Errors
    ///
    /// [`LeaseWrite::Blocked`] when the copy is not a primary taking
    /// operations here (another copy in its slot, relocated or handing
    /// off), else [`LeaseWrite::Failed`].
    pub(super) fn change_retention_leases(
        &self,
        (shard, slot): (&ShardId, &Arc<Mutex<Slot>>),
        change: impl FnOnce(&mut Group) -> Result<Option<RetentionLeases>, TrackerError>,
    ) -> Result<(), LeaseWrite> {
        let Ok(Some(_permit)) = self.primary_permit(shard) else {
            return Err(LeaseWrite::Blocked);
        };
        if !self.slot(shard).is_some_and(|now| Arc::ptr_eq(&now, slot)) {
            return Err(LeaseWrite::Blocked);
        }
        let leases = {
            let mut held = lock(slot);
            let changed = held.with_primary(|_, group| {
                let leading =
                    group.is_primary_mode() && !group.is_relocated() && !group.is_handing_off();
                leading.then(|| change(group))
            });
            let Some(Some(changed)) = changed else {
                return Err(LeaseWrite::Blocked);
            };
            match changed {
                Ok(None) => return Ok(()),
                // ALLOC: the leases, once a lease change.
                Ok(Some(leases)) if persist_primary(&mut held, shard, leases.clone()) => leases,
                Ok(Some(_)) => return Err(LeaseWrite::Failed("not persisted".to_owned())),
                Err(e) => return Err(LeaseWrite::Failed(e.to_string())),
            }
        };
        let sync = LeaseSync::Write {
            leases,
            missing: false,
        };
        if self.send_leases(shard, &sync) {
            Ok(())
        } else {
            Err(LeaseWrite::Failed("not synced to the copies".to_owned()))
        }
    }

    /// Sends `sync` to the copies of `shard`; whether the replication
    /// finished, its copies answering or failed.
    fn send_leases(&self, shard: &ShardId, sync: &LeaseSync) -> bool {
        let state = self.recoveries.committed.get();
        let Some(plan) = self.plan(shard, state.as_deref()) else {
            return false;
        };
        if plan.targets.is_empty() {
            return true;
        }
        let replica = Some(ReplicaCheckpoints {
            global_checkpoint: plan.global_checkpoint,
            max_seq_no_of_updates_or_deletes: plan.max_seq_no,
        });
        let leases = lease_state::set_to_wire(sync.leases());
        // ALLOC: one replica phase a copy, each bounded by MAX_FRAME.
        let mut bodies = Vec::with_capacity(plan.targets.len());
        for target in &plan.targets {
            let mut body = Vec::new();
            let out = &mut Output::new(&mut body, MAX_FRAME);
            let written = match sync {
                LeaseSync::Write { .. } => phase(
                    &target.allocation_id,
                    plan.term,
                    replica,
                    RetentionLeaseSyncRequest {
                        header: header(shard),
                        refresh: RefreshPolicy::None,
                        // ALLOC: the leases, one copy a phase.
                        leases: leases.clone(),
                    },
                )
                .write(out, |r, o| r.write(o)),
                LeaseSync::Background(_) => phase(
                    &target.allocation_id,
                    plan.term,
                    replica,
                    RetentionLeaseBackgroundSyncRequest {
                        header: header(shard),
                        // ALLOC: the leases, one copy a phase.
                        leases: leases.clone(),
                    },
                )
                .write(out, |r, o| r.write(o)),
            };
            if let Err(e) = written {
                oss_obs::warn!(
                    "stock retention lease sync not written",
                    index = shard.index.name.as_str(),
                    shard = shard.id,
                    why = e.to_string().as_str()
                );
                return false;
            }
            bodies.push(body);
        }
        let (action, report) = match sync {
            LeaseSync::Write { .. } => (RETENTION_LEASE_SYNC_REPLICA, Some(LEASE_REPORT)),
            LeaseSync::Background(_) => (RETENTION_LEASE_BACKGROUND_SYNC_REPLICA, None),
        };
        let answers = self.send_all((shard, action, COPY_DEADLINE), &plan.targets, &bodies);
        drop(bodies);
        self.settle((shard, &plan), answers, report).is_ok()
    }
}
