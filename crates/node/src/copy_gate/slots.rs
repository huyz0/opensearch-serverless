//! The bound on confirm calls in flight across the node.

use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Instant;

use super::MAX_IN_FLIGHT;

/// A count of calls in flight, waited on until a deadline.
#[derive(Debug, Default)]
pub(super) struct Slots {
    used: Mutex<usize>,
    freed: Condvar,
}

/// One call's slot, given back when dropped.
pub(super) struct Slot<'a>(&'a Slots);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let mut used = self.0.used.lock().unwrap_or_else(PoisonError::into_inner);
        *used = used.saturating_sub(1);
        drop(used);
        self.0.freed.notify_one();
    }
}

impl Slots {
    /// A slot, or `None` when none frees up before `deadline`.
    pub(super) fn take(&self, deadline: Instant) -> Option<Slot<'_>> {
        let mut used = self.used.lock().unwrap_or_else(PoisonError::into_inner);
        while *used >= MAX_IN_FLIGHT {
            let left = deadline.checked_duration_since(Instant::now())?;
            if left.is_zero() {
                return None;
            }
            used = self
                .freed
                .wait_timeout(used, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        *used = used.saturating_add(1);
        Some(Slot(self))
    }

    #[cfg(test)]
    pub(super) fn used(&self) -> usize {
        *self.used.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
