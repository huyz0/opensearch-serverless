//! One copy of an extent in flight at a time: a holder's copy and the
//! reader worker's claim an extent before copying it, so a copy that fails
//! cannot give back the index slot of one that succeeded.

use std::sync::PoisonError;

use crate::local_copy::{Owned, Shared};

/// One extent claimed for copying; let go, with every waiter woken, when
/// dropped.
pub(in crate::local_copy) struct Claim<'a> {
    shared: &'a Shared,
    extent: Owned,
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.shared
            .copying
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.extent);
        self.shared.copied_one.notify_all();
    }
}

impl Shared {
    /// Claims `extent` for copying, waiting while another copy of it runs,
    /// so a copy that fails cannot give back the index slot of one that
    /// succeeded.
    pub(in crate::local_copy) fn claim(&self, extent: &Owned) -> Claim<'_> {
        let mut copying = self.copying.lock().unwrap_or_else(PoisonError::into_inner);
        while copying.contains(extent) {
            copying = self
                .copied_one
                .wait(copying)
                .unwrap_or_else(PoisonError::into_inner);
        }
        // ALLOC: one extent a copy in flight, bounded by the copying threads.
        copying.insert(extent.clone());
        Claim {
            shared: self,
            // ALLOC: the claimed extent, once a copy.
            extent: extent.clone(),
        }
    }
}
