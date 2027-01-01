//! Making a stock shard's operations durable and visible: a translog sync
//! persists them, a refresh commits Lucene with the checkpoints, and a
//! flush also rolls the translog and drops the generations and commits the
//! safe commit made unneeded (`InternalEngine.flush`).
//!
//! The shared engine opens readers only on a commit, so a refresh here is
//! a Lucene commit where Java's is not; [`super::CombinedDeletionPolicy`]
//! keeps only the safe and the newest commit so they do not pile up, and a
//! flush is told from a refresh by the translog roll.

use std::sync::atomic::Ordering;

use oss_shard_engine::CommitPoint;

use super::{EngineError, LocalShard};
use crate::translog::{TranslogError, TranslogId, TranslogSync};

impl LocalShard<'_> {
    /// Syncs the translog: every operation added so far is durable, the
    /// persisted checkpoint moves over them, and the global checkpoint
    /// given before the sync is the persisted one.
    ///
    /// # Errors
    ///
    /// The translog failing, which fails the shard.
    pub fn sync(&mut self) -> Result<(), EngineError> {
        let taken = self.take_sync()?;
        let ran = taken.run();
        self.finish_sync(ran)
    }

    /// The first half of [`Self::sync`], holding the shard: writes out the
    /// translog's buffer and takes its checkpoint. Run what it returns with
    /// [`PendingSync::run`] after letting the shard go (Java's
    /// `IndexShard.sync(location, listener)`), then hand the outcome to
    /// [`Self::finish_sync`] holding it again.
    ///
    /// # Errors
    ///
    /// The translog failing, which fails the shard.
    pub fn take_sync(&mut self) -> Result<PendingSync, EngineError> {
        self.ensure_open()?;
        let global_checkpoint = self.global_checkpoint;
        match self.translog.take_sync() {
            Ok(taken) => Ok(PendingSync {
                taken,
                global_checkpoint,
            }),
            Err(e) => Err(self.fail(e.into())),
        }
    }

    /// Records what a [`PendingSync`] made durable: the persisted checkpoint
    /// moves over its operations, and its global checkpoint is persisted.
    ///
    /// # Errors
    ///
    /// The sync's failure, which fails the shard.
    pub fn finish_sync(&mut self, ran: SyncOutcome) -> Result<(), EngineError> {
        if ran.translog != self.translog.id() {
            // Taken from a translog since closed (the copy reopened): this
            // one read its state from disk and owes nothing to that sync,
            // but what the sync failed to make durable is not acknowledged.
            return ran.outcome.map(drop).map_err(EngineError::Translog);
        }
        match ran.outcome {
            Ok((persisted, global_checkpoint)) => {
                let earlier = self.translog.take_persisted();
                for seq_no in earlier.into_iter().chain(persisted) {
                    self.tracker.mark_seq_no_as_persisted(seq_no);
                }
                self.synced_global_checkpoint
                    .fetch_max(global_checkpoint, Ordering::AcqRel);
                Ok(())
            }
            Err(e) => Err(self.fail(e.into())),
        }
    }

    /// Makes every processed operation visible to the next reader: commits
    /// with the checkpoints Java's engine writes when Lucene holds writes
    /// no commit has, without rolling the translog.
    ///
    /// # Errors
    ///
    /// The commit failing, which fails the shard.
    pub fn refresh(&mut self) -> Result<(), EngineError> {
        self.ensure_open()?;
        if self.dirty {
            self.commit()?;
        }
        Ok(())
    }

    /// `flush`: rolls the translog and commits when Lucene or the processed
    /// checkpoint moved since the last flush (or `force`), then revisits
    /// the safe commit, as a global checkpoint that moved may make a newer
    /// commit safe, and lets the translog drop what the safe commit holds.
    ///
    /// # Errors
    ///
    /// The translog or the commit failing, which fails the shard.
    pub fn flush(&mut self, force: bool) -> Result<(), EngineError> {
        self.ensure_open()?;
        let needed = force
            || self.dirty
            || self.merged
            || self.tracker.processed_checkpoint() > self.flushed_local_checkpoint;
        if needed {
            self.sync()?;
            if let Err(e) = self.translog.roll_generation() {
                return Err(self.fail(e.into()));
            }
            let local_checkpoint = self.commit()?;
            self.flushed_local_checkpoint = local_checkpoint;
        }
        // The commit may have been skipped (a refresh committed the same
        // operations), so the policy runs again either way.
        if let Err(e) = self.shard.revisit_deletion_policy() {
            return Err(self.fail(EngineError::Engine(e)));
        }
        let safe = self.policy.safe_local_checkpoint();
        // A recovery's history hold keeps the translog below the safe
        // commit; the translog's checkpoint never goes backwards.
        let current = self
            .translog
            .deletion_policy()
            .local_checkpoint_of_safe_commit();
        let keep = if self.history_holds.is_empty() {
            safe
        } else {
            self.trim_checkpoint(safe).max(current)
        };
        let trimmed = self
            .translog
            .deletion_policy()
            .set_local_checkpoint_of_safe_commit(keep)
            .and_then(|()| self.translog.trim_unreferenced_readers());
        trimmed.map_err(|e| self.fail(e.into()))
    }

    /// Takes the new primary term of a promotion: later writes carry it,
    /// and the translog opens a generation in it. Filling the sequence
    /// numbers below the max with no-ops (`fillSeqNoGaps`) is the caller's,
    /// through [`LocalShard::apply`].
    ///
    /// # Errors
    ///
    /// A term below the current one, or the translog failing, which fails
    /// the shard.
    pub fn set_primary_term(&mut self, primary_term: i64) -> Result<(), EngineError> {
        self.ensure_open()?;
        self.translog.set_primary_term(primary_term)?;
        if let Err(e) = self.translog.roll_generation() {
            return Err(self.fail(e.into()));
        }
        self.shard.set_primary_term(primary_term);
        Ok(())
    }

    /// Commits Lucene with the checkpoints; answers the commit's local
    /// checkpoint.
    pub(super) fn commit(&mut self) -> Result<i64, EngineError> {
        // `SoftDeletesPolicy.getMinRetainedSeqNo` with no retention lease
        // and no retained operations: what the persisted global checkpoint
        // passed, never past the safe commit, never backwards.
        let safe = self.policy.safe_local_checkpoint();
        self.min_retained_seq_no = self.min_retained_seq_no.max(
            self.synced_global_checkpoint()
                .saturating_add(1)
                .min(safe.saturating_add(1)),
        );
        let point = self.point();
        let local_checkpoint = point.local_checkpoint;
        self.shard.set_commit_point(Some(point));
        if let Err(e) = self.shard.refresh() {
            return Err(self.fail(EngineError::Engine(e)));
        }
        self.dirty = false;
        self.merged = false;
        Ok(local_checkpoint)
    }

    /// The commit user data a commit made now takes, also set on the
    /// shared engine before anything that may refresh inside it.
    pub(super) fn point(&self) -> CommitPoint {
        CommitPoint {
            local_checkpoint: self.tracker.processed_checkpoint(),
            max_seq_no: self.tracker.max_seq_no(),
            // ALLOC: the two ids, once a commit or a read.
            translog_uuid: self.translog.translog_uuid().to_owned(),
            history_uuid: self.history_uuid.clone(),
            min_retained_seq_no: self.min_retained_seq_no,
            max_unsafe_auto_id_timestamp: self.max_unsafe_auto_id_timestamp,
        }
    }
}

/// A translog sync taken holding the shard, to run without it.
#[derive(Debug)]
#[must_use = "a taken sync makes nothing durable until it runs"]
pub struct PendingSync {
    taken: TranslogSync,
    global_checkpoint: i64,
}

impl PendingSync {
    /// Fsyncs the translog, or waits for another sync's fsync that covers
    /// this one; nothing else waits on it meanwhile.
    pub fn run(self) -> SyncOutcome {
        let global_checkpoint = self.global_checkpoint;
        let translog = self.taken.translog();
        SyncOutcome {
            outcome: self.taken.run().map(|seq_nos| (seq_nos, global_checkpoint)),
            translog,
        }
    }
}

/// What a [`PendingSync`] made durable, for [`LocalShard::finish_sync`].
#[derive(Debug)]
#[must_use = "the shard learns what is durable only from finish_sync"]
pub struct SyncOutcome {
    outcome: Result<(Vec<i64>, i64), TranslogError>,
    translog: TranslogId,
}

impl SyncOutcome {
    /// Whether the sync failed, which fails the shard once finished.
    pub fn failed(&self) -> bool {
        self.outcome.is_err()
    }
}
