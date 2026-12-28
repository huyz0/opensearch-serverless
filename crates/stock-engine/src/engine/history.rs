//! What a recovery source holds of a primary while it copies it: the safe
//! commit's files (`acquireSafeIndexCommit`) and the translog's operations
//! from a sequence number on (`acquireHistoryRetentionLock`), and whether
//! the translog holds every operation from a number on
//! (`hasCompleteHistoryOperations`). The translog is the history source:
//! operations read back from Lucene's soft deletes are not ported.

use super::{EngineError, LocalShard};

/// A commit kept for a recovery source until released.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldCommit {
    /// The commit's generation.
    pub generation: i64,
    /// Its `segments_N` file.
    pub segments_file: String,
    /// Its local checkpoint: every operation up to it is in its files.
    pub local_checkpoint: i64,
}

impl LocalShard<'_> {
    /// Holds the safe commit, which no flush deletes until
    /// [`LocalShard::release_commit`].
    ///
    /// # Errors
    ///
    /// A failed shard, or a policy that has not run (no commit yet).
    pub fn acquire_safe_commit(&mut self) -> Result<HeldCommit, EngineError> {
        self.ensure_open()?;
        let generation = self.policy.safe_generation();
        let Some(segments_file) = lucene_store::directory::segments_file_name(generation) else {
            return Err(EngineError::Engine(
                "the shard has no safe commit yet".to_owned(),
            ));
        };
        self.policy.hold(generation);
        // The policy's checkpoint is the same commit's while no flush ran
        // between the two reads: flushes take `&mut self`.
        let local_checkpoint = self.policy.safe_local_checkpoint();
        Ok(HeldCommit {
            generation,
            segments_file,
            local_checkpoint,
        })
    }

    /// Gives back a commit [`LocalShard::acquire_safe_commit`] held; once
    /// no hold is left, the policy runs again and may delete it.
    ///
    /// # Errors
    ///
    /// The writer failing to delete files, which fails the shard.
    pub fn release_commit(&mut self, commit: &HeldCommit) -> Result<(), EngineError> {
        if self.policy.release(commit.generation)
            && self.failed.is_none()
            && let Err(e) = self.shard.revisit_deletion_policy()
        {
            return Err(self.fail(EngineError::Engine(e)));
        }
        Ok(())
    }

    /// Keeps every translog operation from `from_seq_no` on until
    /// [`LocalShard::release_history`] with the same number.
    pub fn acquire_history(&mut self, from_seq_no: i64) {
        let count = self.history_holds.entry(from_seq_no).or_insert(0);
        *count = count.saturating_add(1);
    }

    /// Gives back a hold [`LocalShard::acquire_history`] took; later
    /// flushes trim what it kept.
    pub fn release_history(&mut self, from_seq_no: i64) {
        if let Some(count) = self.history_holds.get_mut(&from_seq_no) {
            if *count > 1 {
                *count = count.saturating_sub(1);
            } else {
                self.history_holds.remove(&from_seq_no);
            }
        }
    }

    /// The highest local checkpoint of the safe commit the translog may
    /// trim up to: the safe commit's, or below the lowest history hold.
    pub(super) fn trim_checkpoint(&self, safe: i64) -> i64 {
        self.history_holds
            .keys()
            .next()
            .map_or(safe, |from| safe.min(from.saturating_sub(1)))
    }

    /// Whether the translog holds every operation from `from_seq_no` to the
    /// highest sequence number (`hasCompleteHistoryOperations`).
    ///
    /// # Errors
    ///
    /// The translog failing, which fails the shard.
    pub fn has_complete_history(&mut self, from_seq_no: i64) -> Result<bool, EngineError> {
        let max = self.tracker.max_seq_no();
        if from_seq_no > max {
            return Ok(true);
        }
        if from_seq_no < 0 {
            return Ok(false);
        }
        let span = usize::try_from(max.saturating_sub(from_seq_no).saturating_add(1))
            .unwrap_or(usize::MAX);
        // ALLOC: one bit an operation from `from_seq_no` to the max, once a
        // recovery's start.
        let mut seen = vec![0u64; span.div_ceil(64)];
        let mut missing = span;
        let mut snapshot = self.translog_snapshot(from_seq_no, max)?;
        loop {
            let next = snapshot.next();
            let op = match next {
                Ok(Some(op)) => op,
                Ok(None) => break,
                Err(e) => return Err(self.fail(e.into())),
            };
            let Ok(at) = usize::try_from(op.seq_no().saturating_sub(from_seq_no)) else {
                continue;
            };
            let (word, bit) = (at / 64, at % 64);
            if let Some(w) = seen.get_mut(word)
                && *w & (1u64 << bit) == 0
            {
                *w |= 1u64 << bit;
                missing = missing.saturating_sub(1);
            }
        }
        Ok(missing == 0)
    }
}
