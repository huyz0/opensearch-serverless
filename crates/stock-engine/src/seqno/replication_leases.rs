//! The retention-lease half of `ReplicationTracker`: adding, renewing,
//! cloning, removing and expiring leases, and the peer-recovery leases a
//! primary keeps for each copy.

use super::{ReplicationTracker, TrackerError, TrackerSettings};
use crate::seqno::numbers::NO_OPS_PERFORMED;
use crate::seqno::retention_lease::{RetentionLease, RetentionLeases};

/// `ReplicationTracker.PEER_RECOVERY_RETENTION_LEASE_SOURCE`.
pub const PEER_RECOVERY_RETENTION_LEASE_SOURCE: &str = "peer recovery";

/// `getPeerRecoveryRetentionLeaseId`.
pub fn peer_recovery_retention_lease_id(node_id: &str) -> String {
    format!("peer_recovery/{node_id}")
}

/// `SafeCommitInfo`: the safe commit's local checkpoint and documents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SafeCommitInfo {
    /// Its local checkpoint.
    pub local_checkpoint: i64,
    /// Documents in it.
    pub doc_count: i64,
}

/// What [`ReplicationTracker::create_missing_peer_recovery_retention_leases`]
/// asks of the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MissingLeases {
    /// Every copy has its lease: nothing to do.
    None,
    /// Sync these leases, if any were added, then call
    /// [`ReplicationTracker::on_missing_peer_recovery_retention_leases_created`].
    Sync(Option<RetentionLeases>),
}

impl ReplicationTracker {
    /// Takes the index's settings as they change: the lease period and the
    /// file-based recovery threshold are read as each is used, as Java's
    /// `IndexSettings` are.
    pub fn update_settings(&mut self, settings: TrackerSettings) {
        self.settings = settings;
    }

    /// `getRetentionLeases()`.
    pub fn retention_leases(&self) -> &RetentionLeases {
        &self.retention_leases
    }

    /// `getRetentionLeases(true)` on a primary: drops expired leases. A
    /// peer-recovery lease of a current copy never expires; one of a gone
    /// copy expires once every copy started, or when it retains more than a
    /// file-based recovery would copy. The new set, to sync, if any expired.
    pub fn expire_retention_leases(
        &mut self,
        now_millis: i64,
        safe_commit: SafeCommitInfo,
    ) -> Option<RetentionLeases> {
        if !self.primary_mode {
            return None;
        }
        let routing = self.routing.clone().unwrap_or_default();
        let current: Vec<String> = routing
            .copies
            .iter()
            .map(|c| peer_recovery_retention_lease_id(&c.node_id))
            .collect();
        let all_started = routing.all_started();
        let reasonable = if all_started {
            0
        } else {
            self.minimum_reasonable_retained_seq_no(safe_commit)
        };
        let expired = |l: &RetentionLease| {
            if l.source() == PEER_RECOVERY_RETENTION_LEASE_SOURCE {
                if current.iter().any(|id| id == l.id()) {
                    return false;
                }
                if all_started || l.retaining_seq_no() < reasonable {
                    return true;
                }
            }
            now_millis.saturating_sub(l.timestamp()) > self.settings.retention_lease_millis
        };
        if !self.retention_leases.leases().iter().any(expired) {
            return None;
        }
        let kept = self
            .retention_leases
            .leases()
            .iter()
            .filter(|l| !expired(l))
            .cloned()
            .collect();
        self.replace_leases(kept);
        Some(self.retention_leases.clone())
    }

    /// `getMinimumReasonableRetainedSeqNo`: a lease retaining history from
    /// before this is worth less than a file copy.
    fn minimum_reasonable_retained_seq_no(&self, safe_commit: SafeCommitInfo) -> i64 {
        // A document count fits an f64's integers well past any shard's.
        #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
        let copy = (safe_commit.doc_count as f64 * self.settings.file_based_recovery_threshold)
            .ceil() as i64;
        safe_commit
            .local_checkpoint
            .saturating_add(1)
            .saturating_sub(copy)
    }

    /// The leases, as the next version under the operation term.
    fn replace_leases(&mut self, leases: Vec<RetentionLease>) {
        self.retention_leases = self
            .retention_leases
            .next(self.operation_primary_term, leases);
    }

    /// `innerAddRetentionLease`.
    fn inner_add(
        &mut self,
        id: &str,
        retaining_seq_no: i64,
        source: &str,
        now_millis: i64,
    ) -> Result<RetentionLease, TrackerError> {
        if self.retention_leases.contains(id) {
            return Err(TrackerError::LeaseExists(id.to_owned()));
        }
        let lease = RetentionLease::new(id, retaining_seq_no, now_millis, source)
            .map_err(TrackerError::BadLease)?;
        let mut leases = self.retention_leases.leases().to_vec();
        // ALLOC: one lease; a shard holds one per copy and a few readers.
        leases.push(lease.clone());
        self.replace_leases(leases);
        Ok(lease)
    }

    /// `addRetentionLease`: the lease and the set to sync.
    ///
    /// # Errors
    ///
    /// [`TrackerError::LeaseExists`], or a lease the constructor refuses.
    pub fn add_retention_lease(
        &mut self,
        id: &str,
        retaining_seq_no: i64,
        source: &str,
        now_millis: i64,
    ) -> Result<(RetentionLease, RetentionLeases), TrackerError> {
        let lease = self.inner_add(id, retaining_seq_no, source, now_millis)?;
        Ok((lease, self.retention_leases.clone()))
    }

    /// `cloneRetentionLease`: a new lease retaining what `source_id` does.
    ///
    /// # Errors
    ///
    /// [`TrackerError::LeaseNotFound`] or [`TrackerError::LeaseExists`].
    pub fn clone_retention_lease(
        &mut self,
        source_id: &str,
        target_id: &str,
        now_millis: i64,
    ) -> Result<(RetentionLease, RetentionLeases), TrackerError> {
        let source = self
            .retention_leases
            .get(source_id)
            .cloned()
            .ok_or_else(|| TrackerError::LeaseNotFound(source_id.to_owned()))?;
        let lease = self.inner_add(
            target_id,
            source.retaining_seq_no(),
            source.source(),
            now_millis,
        )?;
        Ok((lease, self.retention_leases.clone()))
    }

    /// `renewRetentionLease`: never backwards. Not synced: the periodic
    /// background sync carries it.
    ///
    /// # Errors
    ///
    /// [`TrackerError::LeaseNotFound`] or [`TrackerError::LeaseBackwards`].
    pub fn renew_retention_lease(
        &mut self,
        id: &str,
        retaining_seq_no: i64,
        source: &str,
        now_millis: i64,
    ) -> Result<RetentionLease, TrackerError> {
        let existing = self
            .retention_leases
            .get(id)
            .ok_or_else(|| TrackerError::LeaseNotFound(id.to_owned()))?;
        if retaining_seq_no < existing.retaining_seq_no() {
            return Err(TrackerError::LeaseBackwards(format!(
                "the current retention lease with [{id}] is retaining a higher sequence number [{}] than the new retaining sequence number [{retaining_seq_no}] from [{source}]",
                existing.retaining_seq_no()
            )));
        }
        let lease = RetentionLease::new(id, retaining_seq_no, now_millis, source)
            .map_err(TrackerError::BadLease)?;
        let mut leases: Vec<RetentionLease> = self
            .retention_leases
            .leases()
            .iter()
            .filter(|l| l.id() != id)
            .cloned()
            .collect();
        leases.push(lease.clone());
        self.replace_leases(leases);
        Ok(lease)
    }

    /// `removeRetentionLease`: the set to sync.
    ///
    /// # Errors
    ///
    /// [`TrackerError::LeaseNotFound`].
    pub fn remove_retention_lease(&mut self, id: &str) -> Result<RetentionLeases, TrackerError> {
        if !self.retention_leases.contains(id) {
            return Err(TrackerError::LeaseNotFound(id.to_owned()));
        }
        let kept = self
            .retention_leases
            .leases()
            .iter()
            .filter(|l| l.id() != id)
            .cloned()
            .collect();
        self.replace_leases(kept);
        Ok(self.retention_leases.clone())
    }

    /// `updateRetentionLeasesOnReplica`: only a superseding set applies.
    pub fn update_retention_leases_on_replica(&mut self, leases: RetentionLeases) {
        if leases.supersedes(
            self.retention_leases.primary_term(),
            self.retention_leases.version(),
        ) {
            self.retention_leases = leases;
        }
    }

    /// `addPeerRecoveryRetentionLease`: retains above `global_checkpoint`.
    ///
    /// # Errors
    ///
    /// As [`Self::add_retention_lease`].
    pub fn add_peer_recovery_retention_lease(
        &mut self,
        node_id: &str,
        global_checkpoint: i64,
        now_millis: i64,
    ) -> Result<(RetentionLease, RetentionLeases), TrackerError> {
        self.add_retention_lease(
            &peer_recovery_retention_lease_id(node_id),
            global_checkpoint.saturating_add(1),
            PEER_RECOVERY_RETENTION_LEASE_SOURCE,
            now_millis,
        )
    }

    /// `cloneLocalPeerRecoveryRetentionLease`: the primary's lease, for
    /// `node_id`.
    ///
    /// # Errors
    ///
    /// As [`Self::clone_retention_lease`].
    pub fn clone_local_peer_recovery_retention_lease(
        &mut self,
        node_id: &str,
        now_millis: i64,
    ) -> Result<(RetentionLease, RetentionLeases), TrackerError> {
        let primary_node = self
            .routing
            .as_ref()
            .and_then(|r| r.primary())
            .map(|p| p.node_id.clone())
            .unwrap_or_default();
        self.clone_retention_lease(
            &peer_recovery_retention_lease_id(&primary_node),
            &peer_recovery_retention_lease_id(node_id),
            now_millis,
        )
    }

    /// `removePeerRecoveryRetentionLease`.
    ///
    /// # Errors
    ///
    /// As [`Self::remove_retention_lease`].
    pub fn remove_peer_recovery_retention_lease(
        &mut self,
        node_id: &str,
    ) -> Result<RetentionLeases, TrackerError> {
        self.remove_retention_lease(&peer_recovery_retention_lease_id(node_id))
    }

    /// `getPeerRecoveryRetentionLeases`.
    pub fn peer_recovery_retention_leases(&self) -> Vec<&RetentionLease> {
        self.retention_leases
            .leases()
            .iter()
            .filter(|l| l.source() == PEER_RECOVERY_RETENTION_LEASE_SOURCE)
            .collect()
    }

    /// `renewPeerRecoveryRetentionLeases`: once any copy's lease is half
    /// expired or no longer ahead of its global checkpoint, every copy's is
    /// moved up to its global checkpoint.
    /// Relocation targets are left alone, as Java iterates the table
    /// without them. Only a primary renews.
    pub fn renew_peer_recovery_retention_leases(&mut self, now_millis: i64) {
        let Some(routing) = self.routing.clone().filter(|_| self.primary_mode) else {
            return;
        };
        let renewal = now_millis.saturating_sub(self.settings.retention_lease_millis / 2);
        let needed = routing.shards().any(|copy| {
            let Some(lease) = self
                .retention_leases
                .get(&peer_recovery_retention_lease_id(&copy.node_id))
            else {
                return false;
            };
            lease.timestamp() <= renewal
                || self
                    .checkpoints
                    .get(&copy.allocation_id)
                    .is_some_and(|c| lease.retaining_seq_no() <= c.global_checkpoint)
        });
        if !needed {
            return;
        }
        for copy in routing.shards() {
            let id = peer_recovery_retention_lease_id(&copy.node_id);
            let (Some(lease), Some(c)) = (
                self.retention_leases.get(&id),
                self.checkpoints.get(&copy.allocation_id),
            ) else {
                continue;
            };
            let retain = c.global_checkpoint.saturating_add(1).max(0);
            if lease.retaining_seq_no() <= retain {
                // Forward and present: a renewal cannot fail.
                let _ = self.renew_retention_lease(
                    &id,
                    retain,
                    PEER_RECOVERY_RETENTION_LEASE_SOURCE,
                    now_millis,
                );
            }
        }
    }

    /// `addPeerRecoveryRetentionLeaseForSolePrimary`.
    pub(super) fn add_peer_recovery_retention_lease_for_sole_primary(&mut self, now_millis: i64) {
        let Some(routing) = self.routing.clone() else {
            return;
        };
        let Some(primary) = routing.primary() else {
            return;
        };
        let id = peer_recovery_retention_lease_id(&primary.node_id);
        if !self.retention_leases.contains(&id) {
            let sole = self
                .group
                .as_ref()
                .is_some_and(|g| g.targets == [primary.allocation_id.clone()]);
            if sole {
                let own = self
                    .checkpoints
                    .get(&self.allocation_id)
                    .map_or(UNASSIGNED, |c| c.global_checkpoint);
                let _ = self.inner_add(
                    &id,
                    own.saturating_add(1).max(0),
                    PEER_RECOVERY_RETENTION_LEASE_SOURCE,
                    now_millis,
                );
                self.has_all_peer_recovery_retention_leases = true;
            }
        } else if !self.has_all_peer_recovery_retention_leases
            && routing.copies.iter().all(|c| {
                self.retention_leases
                    .contains(&peer_recovery_retention_lease_id(&c.node_id))
                    || self
                        .checkpoints
                        .get(&c.allocation_id)
                        .is_some_and(|s| !s.tracked)
            })
        {
            self.has_all_peer_recovery_retention_leases = true;
        }
    }

    /// `hasAllPeerRecoveryRetentionLeases`.
    pub fn has_all_peer_recovery_retention_leases(&self) -> bool {
        self.has_all_peer_recovery_retention_leases
    }

    /// `resetHasAllPeerRecoveryRetentionLeases`.
    pub fn reset_has_all_peer_recovery_retention_leases(&mut self) {
        self.has_all_peer_recovery_retention_leases = false;
    }

    /// `createMissingPeerRecoveryRetentionLeases`: a lease for every
    /// tracked copy that lacks one.
    ///
    /// # Errors
    ///
    /// A lease that cannot be added, as Java fails its listener: the flags
    /// stay unset.
    pub fn create_missing_peer_recovery_retention_leases(
        &mut self,
        now_millis: i64,
    ) -> Result<MissingLeases, TrackerError> {
        if self.has_all_peer_recovery_retention_leases {
            return Ok(MissingLeases::None);
        }
        let routing = self.routing.clone().unwrap_or_default();
        let mut added = false;
        for copy in &routing.copies {
            let Some(c) = self.checkpoints.get(&copy.allocation_id).copied() else {
                continue;
            };
            let id = peer_recovery_retention_lease_id(&copy.node_id);
            if c.tracked && !self.retention_leases.contains(&id) {
                self.inner_add(
                    &id,
                    c.global_checkpoint.max(NO_OPS_PERFORMED).saturating_add(1),
                    PEER_RECOVERY_RETENTION_LEASE_SOURCE,
                    now_millis,
                )?;
                added = true;
            }
        }
        Ok(MissingLeases::Sync(
            added.then(|| self.retention_leases.clone()),
        ))
    }

    /// The leases [`Self::create_missing_peer_recovery_retention_leases`]
    /// asked for are synced.
    pub fn on_missing_peer_recovery_retention_leases_created(&mut self) {
        self.has_all_peer_recovery_retention_leases = true;
        self.created_missing_retention_leases = true;
    }

    /// Whether missing peer-recovery leases were created and synced.
    pub fn created_missing_retention_leases(&self) -> bool {
        self.created_missing_retention_leases
    }
}

/// A global checkpoint not yet known.
const UNASSIGNED: i64 = crate::seqno::numbers::UNASSIGNED_SEQ_NO;

#[cfg(test)]
#[path = "replication_leases_tests.rs"]
mod tests;
