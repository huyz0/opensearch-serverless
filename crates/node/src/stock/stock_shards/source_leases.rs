//! The recovering copy's peer-recovery lease, kept by the primary sending
//! its recovery as Java's `RecoverySourceHandler` keeps it:
//!
//! - a file-based recovery drops the target's old lease before the files,
//!   since the copy's global checkpoint may go back, and gets a new one
//!   once the files are sent, before they are cleaned;
//! - an operation-based recovery whose target has no lease gets one before
//!   the operations (`createRetentionLease`). That happens only while the
//!   primary does not use leases in peer recovery (some copy lacks its
//!   lease): once it does, a target with no lease recovers from files.
//!
//! A new lease clones the primary's own (so it retains what the copies
//! retain), or retains from the recovery's start when the primary has
//! none. Each change is made under a primary operation permit, persisted
//! and written to the copies as the `RetentionLeaseSyncAction` Java's
//! tracker starts, and the step waits for it: a primary not taking
//! operations here delays the recovery, which its target asks again for;
//! a change or sync that fails fails it.

use oss_stock_engine::recovery::TargetLease;
use oss_stock_engine::seqno::{RetentionLeases, TrackerError, peer_recovery_retention_lease_id};
use oss_transport::exception::RemoteException;

use super::super::lease_sync::LeaseWrite;
use super::super::primary_group::{Group, now_millis};
use super::{Sending, delayed, failed};

/// The lease the primary's tracker holds for a copy on `node`: what it
/// retains from; missing; or not used, while some copy lacks its lease
/// (Java's `useRetentionLeasesInPeerRecovery`).
pub(super) fn target_lease(group: &mut Group, node: &str) -> TargetLease {
    // ALLOC: the lease's id, once a recovery.
    let id = peer_recovery_retention_lease_id(node);
    if let Some(lease) = group.leases().get(&id) {
        return TargetLease::Retaining(lease.retaining_seq_no());
    }
    if group.tracker_mut().has_all_peer_recovery_retention_leases() {
        TargetLease::Missing
    } else {
        TargetLease::NotUsed
    }
}

impl Sending<'_> {
    /// The lease steps before any file or operation is sent.
    pub(super) fn lease_before(
        &self,
        (seq_no_based, starting_seq_no): (bool, i64),
    ) -> Result<(), RemoteException> {
        if !seq_no_based {
            return self.remove_lease();
        }
        match self.lease {
            TargetLease::Retaining(_) => Ok(()),
            TargetLease::Missing | TargetLease::NotUsed => self.create_lease(starting_seq_no),
        }
    }

    /// `createRetentionLease`: the primary's own lease cloned for the
    /// target, or one retaining from `starting_seq_no` when it has none.
    pub(super) fn create_lease(&self, starting_seq_no: i64) -> Result<(), RemoteException> {
        let node = self.start.target_node.id.as_str();
        let now = now_millis();
        self.change_leases(|group| {
            let tracker = group.tracker_mut();
            match tracker.clone_local_peer_recovery_retention_lease(node, now) {
                Err(TrackerError::LeaseNotFound(_)) => tracker.add_peer_recovery_retention_lease(
                    node,
                    starting_seq_no.saturating_sub(1),
                    now,
                ),
                cloned => cloned,
            }
            .map(|(_, leases)| Some(leases))
        })
    }

    /// `removePeerRecoveryRetentionLease`: the target's old lease dropped,
    /// nothing done when it has none.
    fn remove_lease(&self) -> Result<(), RemoteException> {
        let node = self.start.target_node.id.as_str();
        self.change_leases(|group| {
            match group
                .tracker_mut()
                .remove_peer_recovery_retention_lease(node)
            {
                Ok(leases) => Ok(Some(leases)),
                Err(TrackerError::LeaseNotFound(_)) => Ok(None),
                Err(e) => Err(e),
            }
        })
    }

    fn change_leases(
        &self,
        change: impl FnOnce(&mut Group) -> Result<Option<RetentionLeases>, TrackerError>,
    ) -> Result<(), RemoteException> {
        self.live()?;
        let shard = &self.start.shard;
        match self
            .shards
            .change_retention_leases((shard, &self.slot), change)
        {
            Ok(()) => Ok(()),
            Err(LeaseWrite::Blocked) => Err(delayed("source shard is not an active primary")),
            Err(LeaseWrite::Failed(why)) => Err(failed(format!(
                "the retention leases did not change: {why}"
            ))),
        }
    }
}
