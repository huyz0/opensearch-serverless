//! `Translog.sync` and its halves: taking a sync while the translog is
//! held, and running it without the translog.

use std::sync::Arc;

use super::Translog;
use crate::translog::error::TranslogError;
use crate::translog::sync::{TranslogId, TranslogSync};

impl Translog {
    /// Syncs, keeping the sequence numbers it made durable for the next
    /// [`Self::sync`] to report. It waits for a sync running without the
    /// translog, so a roll or a trim never races one.
    pub(super) fn sync_inner(&mut self) -> Result<(), TranslogError> {
        let taken = self.take_sync()?;
        let durable = self.tragic(|_| taken.run())?;
        // ALLOC: the sequence numbers already held unsynced, moved here.
        self.persisted.extend(durable);
        Ok(())
    }

    /// This translog, to tell its syncs from another's.
    pub fn id(&self) -> TranslogId {
        TranslogId::of(&self.gate)
    }

    /// The first half of a sync, while the translog is held: writes out the
    /// buffer and takes the checkpoint. [`TranslogSync::run`] makes it
    /// durable without the translog and returns this sync's sequence
    /// numbers; those a roll, trim or snapshot made durable stay here for
    /// [`Self::take_persisted`].
    ///
    /// # Errors
    ///
    /// [`TranslogError::Io`], after which the translog is closed.
    pub fn take_sync(&mut self) -> Result<TranslogSync, TranslogError> {
        let (epoch, seq_nos) = self.tragic(|t| {
            let min = t.min_file_generation();
            t.current.prepare_sync(t.global_checkpoint, min, &t.gate)
        })?;
        // Nothing new to write: still durable only once every sync taken
        // before this one ran.
        let epoch = epoch.or_else(|| self.gate.last_offered());
        Ok(TranslogSync::new(Arc::clone(&self.gate), epoch, seq_nos))
    }

    /// `Translog.sync`: makes every added operation durable. Returns the
    /// sequence numbers that became durable.
    ///
    /// # Errors
    ///
    /// [`TranslogError::Io`], after which the translog is closed.
    pub fn sync(&mut self) -> Result<Vec<i64>, TranslogError> {
        self.sync_inner()?;
        Ok(std::mem::take(&mut self.persisted))
    }

    /// The sequence numbers a sync no caller ran made durable (a roll, trim,
    /// snapshot or close syncs on its own), for the holder to mark.
    pub fn take_persisted(&mut self) -> Vec<i64> {
        std::mem::take(&mut self.persisted)
    }

    /// `syncNeeded`. Unlike Java's, false once a sync is taken, before it
    /// ran: the taken sync makes it durable.
    pub fn sync_needed(&self) -> bool {
        self.current
            .sync_needed(self.global_checkpoint, self.min_file_generation())
    }
}

impl Drop for Translog {
    /// Closes the sync gate, waiting for a sync running without the
    /// translog: a sync taken from this translog and run after it is gone
    /// writes nothing.
    fn drop(&mut self) {
        self.gate.close();
    }
}
