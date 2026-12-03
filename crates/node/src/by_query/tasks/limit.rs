//! How many by-query tasks one user may have running on a node.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::{Entry, Tasks};

/// What `serverless.tasks.per_owner.max` is when not set.
pub(super) const DEFAULT_PER_OWNER: usize = 4;

/// The most running tasks one user may hold on a node.
pub(super) struct Cap(AtomicUsize);

impl Cap {
    pub(super) fn new() -> Self {
        Self(AtomicUsize::new(DEFAULT_PER_OWNER))
    }

    /// Whether `owner` already holds as many of `running` as the cap allows. A
    /// task nobody owns, and one whose owner is empty (security is off, so
    /// every caller is the same), is bounded by the node's total only.
    pub(super) fn reached(&self, running: &[Entry], owner: Option<&str>) -> bool {
        let Some(owner) = owner.filter(|o| !o.is_empty()) else {
            return false;
        };
        let held = running
            .iter()
            .filter(|e| !e.scheduled && e.owner.as_deref() == Some(owner))
            .count();
        held >= self.0.load(Ordering::Relaxed)
    }
}

impl Tasks {
    /// Sets the most running tasks one user may hold (at least one), from the
    /// node's settings at start.
    pub fn set_per_owner_max(&self, most: usize) {
        self.per_owner.0.store(most.max(1), Ordering::Relaxed);
    }
}
