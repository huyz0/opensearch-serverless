//! The replicated requests a primary sends its copies besides the shard
//! bulk: the global checkpoint and retention lease syncs, and the resync a
//! promoted primary sends its replicas, with the translog operations a
//! resync and a peer recovery carry.

pub mod operation;
pub mod sync;

pub use operation::{DeleteOp, IndexOp, NoOp, Operation};
pub use sync::{
    GlobalCheckpointSyncRequest, ReplicationResponse, ResyncReplicationRequest,
    RetentionLeaseBackgroundSyncRequest, RetentionLeaseSyncRequest, RetentionLeases, read_bare,
    read_concrete,
};

use crate::Error;

/// The action names of the replicated syncs. Each is sent to the primary's
/// node, then with `[p]` to the primary and `[r]` to every replica.
pub mod actions {
    /// `GlobalCheckpointSyncAction.ACTION_NAME`.
    pub const GLOBAL_CHECKPOINT_SYNC: &str = "indices:admin/seq_no/global_checkpoint_sync";
    /// Its primary phase.
    pub const GLOBAL_CHECKPOINT_SYNC_PRIMARY: &str =
        "indices:admin/seq_no/global_checkpoint_sync[p]";
    /// Its replica phase.
    pub const GLOBAL_CHECKPOINT_SYNC_REPLICA: &str =
        "indices:admin/seq_no/global_checkpoint_sync[r]";
    /// `RetentionLeaseSyncAction.ACTION_NAME`.
    pub const RETENTION_LEASE_SYNC: &str = "indices:admin/seq_no/retention_lease_sync";
    /// Its primary phase.
    pub const RETENTION_LEASE_SYNC_PRIMARY: &str = "indices:admin/seq_no/retention_lease_sync[p]";
    /// Its replica phase.
    pub const RETENTION_LEASE_SYNC_REPLICA: &str = "indices:admin/seq_no/retention_lease_sync[r]";
    /// `RetentionLeaseBackgroundSyncAction.ACTION_NAME`.
    pub const RETENTION_LEASE_BACKGROUND_SYNC: &str =
        "indices:admin/seq_no/retention_lease_background_sync";
    /// Its primary phase.
    pub const RETENTION_LEASE_BACKGROUND_SYNC_PRIMARY: &str =
        "indices:admin/seq_no/retention_lease_background_sync[p]";
    /// Its replica phase.
    pub const RETENTION_LEASE_BACKGROUND_SYNC_REPLICA: &str =
        "indices:admin/seq_no/retention_lease_background_sync[r]";
    /// `TransportResyncReplicationAction.ACTION_NAME`.
    pub const RESYNC: &str = "internal:index/seq_no/resync";
    /// Its primary phase.
    pub const RESYNC_PRIMARY: &str = "internal:index/seq_no/resync[p]";
    /// Its replica phase.
    pub const RESYNC_REPLICA: &str = "internal:index/seq_no/resync[r]";

    /// Every replicated sync action and its phases.
    pub const ALL: [&str; 12] = [
        GLOBAL_CHECKPOINT_SYNC,
        GLOBAL_CHECKPOINT_SYNC_PRIMARY,
        GLOBAL_CHECKPOINT_SYNC_REPLICA,
        RETENTION_LEASE_SYNC,
        RETENTION_LEASE_SYNC_PRIMARY,
        RETENTION_LEASE_SYNC_REPLICA,
        RETENTION_LEASE_BACKGROUND_SYNC,
        RETENTION_LEASE_BACKGROUND_SYNC_PRIMARY,
        RETENTION_LEASE_BACKGROUND_SYNC_REPLICA,
        RESYNC,
        RESYNC_PRIMARY,
        RESYNC_REPLICA,
    ];
}

/// A replicated sync action's name, checked: any other is refused by name.
///
/// # Errors
///
/// [`Error::Unsupported`] naming an action not in [`actions::ALL`].
pub fn action(name: &str) -> Result<&'static str, Error> {
    actions::ALL
        .iter()
        .find(|known| **known == name)
        .copied()
        .ok_or_else(|| Error::unsupported("a replicated sync action", name))
}
