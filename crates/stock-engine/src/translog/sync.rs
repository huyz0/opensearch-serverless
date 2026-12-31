//! `TranslogWriter.syncUpTo` split as Java splits it: the buffer is written
//! and the checkpoint taken while the caller holds the translog, then the
//! fsync and the checkpoint write run without it, under the translog's own
//! sync lock, so other writers keep adding meanwhile. Whoever holds the sync
//! lock writes the newest checkpoint taken so far, so callers waiting behind
//! one fsync share the next (`AsyncIOProcessor`'s grouped syncs).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use super::checkpoint::Checkpoint;
use super::disk::TranslogFile;
use super::error::TranslogError;

/// One checkpoint to make durable: the open generation's file and
/// `translog.ckp`, and what the checkpoint says.
#[derive(Clone)]
pub(crate) struct CheckpointIo {
    pub(crate) file: Arc<dyn TranslogFile>,
    pub(crate) checkpoint_file: Arc<dyn TranslogFile>,
    pub(crate) checkpoint: Checkpoint,
    /// Taken in order while the translog is held: a later one covers every
    /// byte an earlier one names, or a roll synced those first.
    pub(crate) epoch: u64,
}

/// The newest epoch made durable, behind the sync lock.
#[derive(Default)]
struct Written {
    epoch: u64,
}

/// A translog's sync lock (`TranslogWriter.syncLock`) and the newest
/// checkpoint taken, which the next fsync writes.
#[derive(Default)]
pub(crate) struct SyncGate {
    /// Held for the fsync and the checkpoint write, never while the
    /// translog's holder waits for anything else.
    written: Mutex<Written>,
    /// Set when a sync or the translog failed, or it closed; read without the sync lock, so a holder of
    /// the translog never waits for an fsync to learn it.
    failed: AtomicBool,
    /// The newest checkpoint taken; held only to swap it.
    newest: Mutex<Option<CheckpointIo>>,
    /// The epoch the next checkpoint taken gets.
    next_epoch: Mutex<u64>,
}

impl SyncGate {
    /// Records `io` as the newest checkpoint taken, numbering it. Called
    /// while the translog is held, so epochs follow the order checkpoints
    /// were taken in.
    pub(crate) fn offer(
        &self,
        file: Arc<dyn TranslogFile>,
        checkpoint_file: Arc<dyn TranslogFile>,
        checkpoint: Checkpoint,
    ) -> u64 {
        let mut next = self
            .next_epoch
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *next = next.saturating_add(1);
        let epoch = *next;
        *self.newest.lock().unwrap_or_else(PoisonError::into_inner) = Some(CheckpointIo {
            file,
            checkpoint_file,
            checkpoint,
            epoch,
        });
        epoch
    }

    /// The newest epoch offered, `None` before any: a sync with nothing new to
    /// write must still wait for it, since a sync taken earlier may not
    /// have run yet.
    pub(crate) fn last_offered(&self) -> Option<u64> {
        let last = *self
            .next_epoch
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        (last > 0).then_some(last)
    }

    /// Whether a sync failed, which closes the translog.
    pub(crate) fn failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    /// Fails the gate without waiting for a running sync: the translog
    /// failed, so no sync from it may report success after this.
    pub(crate) fn fail(&self) {
        self.failed.store(true, Ordering::Release);
    }

    /// Forgets the checkpoint offered for a generation a roll closed, once
    /// a running sync ends. A roll syncs first, so every epoch offered is
    /// durable and no later run needs it.
    pub(crate) fn rolled(&self) {
        let _written = self.written.lock().unwrap_or_else(PoisonError::into_inner);
        *self.newest.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Closes the gate for good, once a running sync ends: a sync taken
    /// earlier and run later writes nothing, so it cannot put back an older
    /// `translog.ckp` over one a later translog on the same files wrote.
    pub(crate) fn close(&self) {
        let _written = self.written.lock().unwrap_or_else(PoisonError::into_inner);
        self.failed.store(true, Ordering::Release);
    }

    /// Makes the checkpoint numbered `epoch` durable, unless a later one
    /// already is: fsyncs the generation, then writes and fsyncs
    /// `translog.ckp`, for the newest checkpoint taken so far.
    ///
    /// # Errors
    ///
    /// [`TranslogError::Io`] from the disk, or [`TranslogError::Closed`]
    /// after an earlier sync failed: either closes the translog.
    pub(crate) fn sync_through(&self, epoch: u64) -> Result<(), TranslogError> {
        let mut written = self.written.lock().unwrap_or_else(PoisonError::into_inner);
        if self.failed() {
            return Err(TranslogError::Closed);
        }
        if written.epoch >= epoch {
            return Ok(());
        }
        let newest = self
            .newest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let Some(io) = newest.filter(|io| io.epoch >= epoch) else {
            // Only a checkpoint taken earlier than `epoch` is offered: the
            // offer of `epoch` itself always precedes this call.
            // ALLOC: an error message, once, on a broken caller contract.
            return Err(TranslogError::Refused(format!(
                "no checkpoint taken for sync {epoch}"
            )));
        };
        let done = (|| {
            io.file.sync()?;
            io.checkpoint_file.write_at(0, &io.checkpoint.encode())?;
            io.checkpoint_file.sync()
        })();
        match done {
            Ok(()) => {
                written.epoch = io.epoch;
                Ok(())
            }
            Err(e) => {
                self.failed.store(true, Ordering::Release);
                Err(e.into())
            }
        }
    }
}

/// A sync taken while the translog was held: run it with
/// [`TranslogSync::run`] after letting the translog go, then report what it
/// made durable to the translog's holder.
#[must_use = "a taken sync makes nothing durable until it runs"]
pub struct TranslogSync {
    gate: Arc<SyncGate>,
    /// The checkpoint to make durable, if anything changed.
    epoch: Option<u64>,
    /// The sequence numbers durable once it ran.
    seq_nos: Vec<i64>,
}

impl std::fmt::Debug for TranslogSync {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TranslogSync")
            .field("epoch", &self.epoch)
            .field("seq_nos", &self.seq_nos.len())
            .finish_non_exhaustive()
    }
}

/// Names one open translog, to tell a sync's own from one opened after it.
#[derive(Clone)]
pub struct TranslogId(Arc<SyncGate>);

impl PartialEq for TranslogId {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for TranslogId {}

impl std::fmt::Debug for TranslogId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("TranslogId")
            .field(&Arc::as_ptr(&self.0))
            .finish()
    }
}

impl TranslogId {
    pub(crate) fn of(gate: &Arc<SyncGate>) -> Self {
        Self(Arc::clone(gate))
    }
}

impl TranslogSync {
    /// The translog this sync was taken from.
    pub fn translog(&self) -> TranslogId {
        TranslogId::of(&self.gate)
    }

    pub(crate) fn new(gate: Arc<SyncGate>, epoch: Option<u64>, seq_nos: Vec<i64>) -> Self {
        Self {
            gate,
            epoch,
            seq_nos,
        }
    }

    /// Fsyncs, or waits for the fsync of another sync that covers this one.
    /// Returns the sequence numbers made durable.
    ///
    /// # Errors
    ///
    /// [`TranslogError::Io`] from the disk, or [`TranslogError::Closed`]
    /// after an earlier sync failed or the translog closed: the translog is
    /// closed after either.
    pub fn run(self) -> Result<Vec<i64>, TranslogError> {
        if let Some(epoch) = self.epoch {
            self.gate.sync_through(epoch)?;
        }
        Ok(self.seq_nos)
    }
}
