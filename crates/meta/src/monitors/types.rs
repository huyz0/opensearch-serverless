//! The values a monitor put and delete take and return.

use oss_format::MonitorEntry;

/// What a [`super::Monitors::put`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonitorPut {
    /// The monitor's write count: 1 for its first put.
    pub version: i64,
    /// The index's change count after the put, the monitor's `_seq_no`.
    pub seq_no: i64,
    /// Whether the id was already there.
    pub replaced: bool,
}

/// What a put requires of the id's current entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PutGuard {
    /// Nothing: a new id or a replacement.
    Any,
    /// The id must not exist.
    Absent,
    /// The id must exist, and its `_seq_no` must be `if_seq_no` when given.
    Exists {
        /// The `_seq_no` the caller read, if it asked for one.
        if_seq_no: Option<i64>,
    },
}

/// Why a put wrote nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PutRefusal {
    /// [`PutGuard::Absent`] and the id exists.
    AlreadyExists,
    /// [`PutGuard::Exists`] and the id does not.
    NotFound,
    /// [`PutGuard::Exists`] with an `if_seq_no` the entry does not have.
    Conflict,
    /// A workflow names a delegate that is not a monitor of the tenant.
    BadDelegate,
}

/// What a delete of a monitor or a workflow did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MonitorDeleted {
    /// The entry is gone; for a workflow deleted with its delegates, the
    /// delegates that went with it.
    Removed(MonitorEntry, Vec<String>),
    /// The tenant has no such monitor, or workflow.
    Missing,
    /// Other workflows name the monitors (or, deleting a workflow with its
    /// delegates, some of its delegates): nothing was deleted.
    InUse(Vec<String>),
}

/// What a put did: it stored the monitor, or refused for its guard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PutOutcome {
    /// The monitor is stored.
    Stored(MonitorPut),
    /// Nothing was written.
    Refused(PutRefusal),
}

/// A monitor's entry, its index position and the workflows naming it.
pub type WithWorkflows = (MonitorEntry, usize, Vec<(String, MonitorEntry)>);

impl MonitorDeleted {
    /// Whether the entry went.
    pub fn is_removed(&self) -> bool {
        matches!(self, Self::Removed(..))
    }
}
