//! How a change of a tenant's monitor index ended, and what a put's swaps
//! may have done unseen: a swap whose answer was lost may have applied.

use oss_format::{MonitorEntry, MonitorIndex};

use super::PutRefusal;

/// How a change of the index ended.
pub(super) enum Changed {
    /// Swapped: the new change count, the replaced entry, and whether any
    /// monitor is enabled now.
    Done(i64, Option<MonitorEntry>, bool),
    Refused(PutRefusal),
}

/// What a put's swaps may have done unseen: a swap whose answer was lost
/// may have applied.
#[derive(Default)]
pub(super) struct Sent {
    /// Whether a swap naming the put's body may have applied.
    pub(super) maybe_named: bool,
    /// The entry the last such swap replaced.
    pub(super) replaced: Option<MonitorEntry>,
}

impl Sent {
    /// The put as done when `index` names its body under `id`: a swap whose
    /// answer was lost applied.
    pub(super) fn landed(
        &mut self,
        index: &MonitorIndex,
        id: &str,
        content: &str,
    ) -> Option<Changed> {
        let entry = index
            .get(id)
            .filter(|e| self.maybe_named && e.content == content)?;
        Some(Changed::Done(
            entry.seq_no,
            self.replaced.take(),
            index.any_enabled(),
        ))
    }
}
