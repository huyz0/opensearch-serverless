//! The last state version this node's data plane settled, and a wake for
//! each newer one, for the shard actions that wait on the applied state.

use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

/// The last settled version, and a wake for each newer one.
pub(super) struct Seen {
    version: Mutex<i64>,
    pub(super) newer: Condvar,
}

impl Seen {
    /// Seen at `version`.
    pub(super) fn new(version: i64) -> Self {
        Self {
            version: Mutex::new(version),
            newer: Condvar::new(),
        }
    }

    /// The version, held while a waiter looks at it.
    pub(super) fn lock(&self) -> MutexGuard<'_, i64> {
        self.version.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes `version` settled, waking the waiters when it is newer.
    pub(super) fn note(&self, version: i64) {
        let mut seen = self.lock();
        if version > *seen {
            *seen = version;
            self.newer.notify_all();
        }
    }
}
