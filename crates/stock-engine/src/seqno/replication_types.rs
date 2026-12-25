//! The values `ReplicationTracker` takes and gives: its settings, a copy's
//! checkpoint state, the replication group, the primary context a
//! relocation hands over, and its refusals.

use std::collections::{BTreeMap, BTreeSet};

use oss_transport::WireError;
use oss_transport::stream::{Input, Output};

use super::numbers::UNASSIGNED_SEQ_NO;
use super::routing::ShardRoutingTable;

/// The index settings the tracker reads.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackerSettings {
    /// `index.soft_deletes.enabled`.
    pub soft_deletes: bool,
    /// Whether the index is open.
    pub index_open: bool,
    /// `index.soft_deletes.retention_lease.period`, in milliseconds.
    pub retention_lease_millis: i64,
    /// `index.recovery.file_based_threshold`.
    pub file_based_recovery_threshold: f64,
}

impl Default for TrackerSettings {
    /// Java's defaults: soft deletes on, open, 12 hours, 0.1.
    fn default() -> Self {
        Self {
            soft_deletes: true,
            index_open: true,
            retention_lease_millis: 12 * 60 * 60 * 1000,
            file_based_recovery_threshold: 0.1,
        }
    }
}

/// `CheckpointState`: what the primary knows of one copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckpointState {
    /// The copy's local checkpoint.
    pub local_checkpoint: i64,
    /// The global checkpoint the copy last reported knowing.
    pub global_checkpoint: i64,
    /// Whether it bounds the global checkpoint.
    pub in_sync: bool,
    /// Whether operations are sent to it.
    pub tracked: bool,
    /// Whether it is replicated by documents (always here).
    pub replicated: bool,
}

impl CheckpointState {
    pub(crate) fn new(in_sync: bool, tracked: bool) -> Self {
        Self {
            local_checkpoint: UNASSIGNED_SEQ_NO,
            global_checkpoint: UNASSIGNED_SEQ_NO,
            in_sync,
            tracked,
            replicated: true,
        }
    }

    /// `writeTo`, for a peer at 2.5.0 or later.
    ///
    /// # Errors
    ///
    /// The output's bound.
    pub fn write(&self, o: &mut Output<'_>) -> Result<(), WireError> {
        o.zlong(self.local_checkpoint)?;
        o.zlong(self.global_checkpoint)?;
        o.bool(self.in_sync)?;
        o.bool(self.tracked)?;
        o.bool(self.replicated)
    }

    /// `CheckpointState(StreamInput)`, from a peer at 2.5.0 or later.
    ///
    /// # Errors
    ///
    /// The bytes break the encoding.
    pub fn read(i: &mut Input<'_>) -> Result<Self, WireError> {
        Ok(Self {
            local_checkpoint: i.zlong("checkpoint state local checkpoint")?,
            global_checkpoint: i.zlong("checkpoint state global checkpoint")?,
            in_sync: i.bool("checkpoint state in sync")?,
            tracked: i.bool("checkpoint state tracked")?,
            replicated: i.bool("checkpoint state replicated")?,
        })
    }
}

/// `ReplicationGroup`: the copies a write goes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplicationGroup {
    /// Copies that bound the global checkpoint.
    pub in_sync: BTreeSet<String>,
    /// Copies operations are sent to.
    pub tracked: BTreeSet<String>,
    /// In-sync copies no longer in the routing table.
    pub unavailable_in_sync: BTreeSet<String>,
    /// Assigned, tracked copies: where a write is replicated.
    pub targets: Vec<String>,
    /// Bumped by every change.
    pub version: i64,
}

/// `PrimaryContext`: what a relocating primary hands its target.
#[derive(Debug, Clone, PartialEq)]
pub struct PrimaryContext {
    /// The last cluster state version applied.
    pub cluster_state_version: i64,
    /// Every copy's checkpoints.
    pub checkpoints: BTreeMap<String, CheckpointState>,
    /// The routing it applied.
    pub routing: ShardRoutingTable,
}

/// The outcome of [`ReplicationTracker::mark_allocation_id_as_in_sync`](super::replication::ReplicationTracker::mark_allocation_id_as_in_sync).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InSync {
    /// The copy is in sync.
    Done,
    /// The copy is behind the global checkpoint; it turns in sync once its
    /// local checkpoint reaches it, and holds the global checkpoint until.
    Pending,
}

/// A call the tracker refuses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrackerError {
    /// `IllegalStateException`: no checkpoint for this allocation id.
    Untracked(String),
    /// `RetentionLeaseAlreadyExistsException`.
    LeaseExists(String),
    /// `RetentionLeaseNotFoundException`.
    LeaseNotFound(String),
    /// `RetentionLeaseInvalidRetainingSeqNoException`: a renewal backwards.
    LeaseBackwards(String),
    /// A lease the constructor refuses.
    BadLease(String),
    /// A call Java only asserts against: the wrong mode or copy state.
    Refused(String),
}

impl std::fmt::Display for TrackerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Untracked(id) => {
                write!(
                    f,
                    "no local checkpoint tracking information available for {id}"
                )
            }
            Self::LeaseExists(id) => write!(f, "retention lease with ID [{id}] already exists"),
            Self::LeaseNotFound(id) => write!(f, "retention lease with ID [{id}] not found"),
            Self::LeaseBackwards(m) | Self::BadLease(m) | Self::Refused(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for TrackerError {}
