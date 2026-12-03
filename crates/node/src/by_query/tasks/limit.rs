//! How many by-query tasks one user may have running on a node.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::Entry;

/// What `serverless.tasks.per_owner.max` is when not set.
pub(in crate::by_query) const DEFAULT_PER_OWNER: usize = 8;

static PER_OWNER_MAX: AtomicUsize = AtomicUsize::new(DEFAULT_PER_OWNER);

/// Sets the most running tasks one user may hold, from the node's settings
/// at start.
pub fn set_per_owner_max(most: usize) {
    PER_OWNER_MAX.store(most.max(1), Ordering::Relaxed);
}

/// Whether `owner` already holds as many of `running` as the cap allows. A
/// task nobody owns, and one whose owner is empty (security is off, so every
/// caller is the same), is bounded by the node's total only.
pub(super) fn over_cap(running: &[Entry], owner: Option<&str>) -> bool {
    let Some(owner) = owner.filter(|o| !o.is_empty()) else {
        return false;
    };
    let held = running
        .iter()
        .filter(|e| !e.scheduled && e.owner.as_deref() == Some(owner))
        .count();
    held >= PER_OWNER_MAX.load(Ordering::Relaxed)
}
