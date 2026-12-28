//! The replicated requests a primary sends its copies besides the shard
//! bulk: the global checkpoint and retention lease syncs, and the resync a
//! promoted primary sends its replicas, with the translog operations a
//! resync and a peer recovery carry.

pub mod operation;
pub mod sync;

pub use operation::{DeleteOp, IndexOp, NoOp, Operation};
pub use sync::{
    GlobalCheckpointSyncRequest, ReplicationResponse, ResyncReplicationRequest,
    RetentionLeaseBackgroundSyncRequest, RetentionLeaseSyncRequest, RetentionLeases, read_concrete,
};

/// The action names of the replicated syncs. Each is sent to the primary's
/// node, then with `[p]` to the primary and `[r]` to every replica.
pub mod actions {
    /// `GlobalCheckpointSyncAction.ACTION_NAME`.
    pub const GLOBAL_CHECKPOINT_SYNC: &str = "indices:admin/seq_no/global_checkpoint_sync";
    /// Its replica phase.
    pub const GLOBAL_CHECKPOINT_SYNC_REPLICA: &str =
        "indices:admin/seq_no/global_checkpoint_sync[r]";
    /// `RetentionLeaseSyncAction.ACTION_NAME`.
    pub const RETENTION_LEASE_SYNC: &str = "indices:admin/seq_no/retention_lease_sync";
    /// Its replica phase.
    pub const RETENTION_LEASE_SYNC_REPLICA: &str = "indices:admin/seq_no/retention_lease_sync[r]";
    /// `RetentionLeaseBackgroundSyncAction.ACTION_NAME`.
    pub const RETENTION_LEASE_BACKGROUND_SYNC: &str =
        "indices:admin/seq_no/retention_lease_background_sync";
    /// Its replica phase.
    pub const RETENTION_LEASE_BACKGROUND_SYNC_REPLICA: &str =
        "indices:admin/seq_no/retention_lease_background_sync[r]";
    /// `TransportResyncReplicationAction.ACTION_NAME`.
    pub const RESYNC: &str = "internal:index/seq_no/resync";
    /// Its replica phase.
    pub const RESYNC_REPLICA: &str = "internal:index/seq_no/resync[r]";
}
