//! Making a stock shard's operations durable and visible: a translog sync
//! persists them, a refresh commits Lucene with the checkpoints, and a
//! flush also rolls the translog and drops the generations the commit made
//! unneeded (`InternalEngine.flush`).

use oss_shard_engine::CommitPoint;

use super::{EngineError, LocalShard};

impl LocalShard<'_> {
    /// Syncs the translog: every operation added so far is durable, and
    /// the persisted checkpoint moves over them.
    ///
    /// # Errors
    ///
    /// The translog failing, after which the shard must be failed.
    pub fn sync(&mut self) -> Result<(), EngineError> {
        for seq_no in self.translog.sync()? {
            self.tracker.mark_seq_no_as_persisted(seq_no);
        }
        Ok(())
    }

    /// Makes every processed operation visible to the next reader. The
    /// shared engine refreshes by committing, so this commits with the
    /// checkpoints Java's engine writes, without rolling the translog.
    ///
    /// # Errors
    ///
    /// The commit failing, after which the shard must be failed.
    pub fn refresh(&mut self) -> Result<(), EngineError> {
        self.commit()
    }

    /// `flush`: rolls the translog, commits, then lets the translog drop
    /// what the commit holds. With `force` false a shard with nothing to
    /// commit writes nothing.
    ///
    /// # Errors
    ///
    /// The translog or the commit failing, after which the shard must be
    /// failed.
    pub fn flush(&mut self, force: bool) -> Result<(), EngineError> {
        if !force && self.tracker.max_seq_no() <= self.committed_max_seq_no {
            return Ok(());
        }
        self.sync()?;
        self.translog.roll_generation()?;
        self.commit()?;
        // The commit is the safe one only once the global checkpoint is
        // past it (`CombinedDeletionPolicy`); until then the translog keeps
        // what a copy behind it may need.
        self.translog
            .deletion_policy()
            .set_local_checkpoint_of_safe_commit(self.policy.safe_local_checkpoint())?;
        self.translog.trim_unreferenced_readers()?;
        Ok(())
    }

    /// Takes the new primary term of a promotion: later writes carry it,
    /// and the translog opens a generation in it.
    ///
    /// # Errors
    ///
    /// A term below the current one, or the translog failing.
    pub fn set_primary_term(&mut self, primary_term: i64) -> Result<(), EngineError> {
        self.translog.set_primary_term(primary_term)?;
        self.translog.roll_generation()?;
        self.shard.set_primary_term(primary_term);
        Ok(())
    }

    fn commit(&mut self) -> Result<(), EngineError> {
        // `SoftDeletesPolicy.getMinRetainedSeqNo` with no retention lease
        // and no retained operations: what the global checkpoint passed,
        // never past the safe commit, never backwards.
        let safe = self
            .translog
            .deletion_policy()
            .local_checkpoint_of_safe_commit();
        self.min_retained_seq_no = self.min_retained_seq_no.max(
            self.global_checkpoint()
                .saturating_add(1)
                .min(safe.saturating_add(1)),
        );
        let point = self.point();
        let (local_checkpoint, max_seq_no) = (point.local_checkpoint, point.max_seq_no);
        self.shard.set_commit_point(Some(point));
        self.shard.refresh().map_err(EngineError::Engine)?;
        self.committed_local_checkpoint = local_checkpoint;
        self.committed_max_seq_no = max_seq_no;
        Ok(())
    }

    /// The commit user data a commit made now takes, also set on the
    /// shared engine before anything that may refresh inside it.
    pub(super) fn point(&self) -> CommitPoint {
        CommitPoint {
            local_checkpoint: self.tracker.processed_checkpoint(),
            max_seq_no: self.tracker.max_seq_no(),
            // ALLOC: the two ids, once a commit or a realtime read.
            translog_uuid: self.translog.translog_uuid().to_owned(),
            history_uuid: self.history_uuid.clone(),
            min_retained_seq_no: self.min_retained_seq_no,
            max_unsafe_auto_id_timestamp: self.max_unsafe_auto_id_timestamp,
        }
    }
}
