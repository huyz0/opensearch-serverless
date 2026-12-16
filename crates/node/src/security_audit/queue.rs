//! The audit log queue's size in force and the way a line joins it.

use std::sync::atomic::Ordering;
use std::sync::mpsc::SyncSender;

use super::{Audit, Line};

impl Audit {
    /// How many lines may wait for the log: the register's setting when the node follows it,
    /// else the start's.
    pub(super) fn limit(&self) -> usize {
        self.stored
            .as_ref()
            .and_then(|(_, rt)| rt.current().audit_queue)
            .unwrap_or(self.settings.queue)
    }

    /// Puts `item` on the log queue unless `limit` lines already wait.
    pub(super) fn put(&self, queue: &SyncSender<Line>, item: Line) -> bool {
        if self.pending.fetch_add(1, Ordering::Relaxed) >= self.limit() {
            self.pending.fetch_sub(1, Ordering::Relaxed);
            return false;
        }
        if queue.try_send(item).is_err() {
            self.pending.fetch_sub(1, Ordering::Relaxed);
            return false;
        }
        true
    }
}
