//! Making a new stock shard and opening one that exists, as
//! `Store.createEmpty` with `Translog.createEmptyTranslog` and the
//! `InternalEngine` constructor with `recoverFromTranslog` do.

use std::sync::Arc;
use std::sync::atomic::AtomicI64;

use lucene_store::Directory;
use oss_doc::mapping::Mapping;
use oss_shard_engine::ids::new_id;
use oss_shard_engine::knn::open_writer;
use oss_shard_engine::{
    CommitPoint, HISTORY_UUID_KEY, LOCAL_CHECKPOINT_KEY, MAX_SEQ_NO_KEY,
    MAX_UNSAFE_AUTO_ID_TIMESTAMP_KEY, MIN_RETAINED_SEQ_NO_KEY, Shard, TRANSLOG_UUID_KEY,
};

use super::{CombinedDeletionPolicy, EngineError, LocalShard};
use crate::seqno::{LocalCheckpointTracker, NO_OPS_PERFORMED};
use crate::translog::{DEFAULT_BUFFER_SIZE, Translog, TranslogDisk, read_global_checkpoint};

/// The milliseconds clock a shard keeps deletes and idle time by.
pub type Clock<'d> = Box<dyn Fn() -> u64 + Send + 'd>;

impl<'d> LocalShard<'d> {
    /// A new, empty shard in `dir` (which holds no index) with its
    /// translog on `disk` (which holds none): one empty commit naming a new
    /// translog and history, then opened as [`LocalShard::open`] does.
    ///
    /// # Errors
    ///
    /// The directory or translog disk failing, or already holding a shard.
    pub fn create(
        dir: &'d dyn Directory,
        disk: Arc<dyn TranslogDisk>,
        mapping: Arc<Mapping>,
        primary_term: i64,
        clock: Clock<'d>,
    ) -> Result<Self, EngineError> {
        let translog_uuid = new_id().map_err(|e| EngineError::Engine(e.to_string()))?;
        let history_uuid = new_id().map_err(|e| EngineError::Engine(e.to_string()))?;
        Translog::create_empty(
            disk.as_ref(),
            &translog_uuid,
            NO_OPS_PERFORMED,
            primary_term,
            1,
        )?;
        let (writer, _) = open_writer(dir, &mapping).map_err(EngineError::Engine)?;
        if !writer.live_commit_data().is_empty() {
            return Err(EngineError::Corrupted(
                "a new shard's directory already holds a commit".to_owned(),
            ));
        }
        let mut shard = Shard::new(
            dir,
            writer,
            Arc::clone(&mapping),
            primary_term,
            Box::new(|| 0),
        )
        .map_err(EngineError::Engine)?;
        shard.set_commit_point(Some(CommitPoint {
            local_checkpoint: NO_OPS_PERFORMED,
            max_seq_no: NO_OPS_PERFORMED,
            translog_uuid,
            history_uuid,
            min_retained_seq_no: 0,
            max_unsafe_auto_id_timestamp: -1,
        }));
        shard.refresh().map_err(EngineError::Engine)?;
        drop(shard);
        Ok(Self::open(dir, disk, mapping, primary_term, clock)?.0)
    }

    /// Opens the shard `dir` and `disk` hold: reads the last commit's user
    /// data, opens the translog it names, and replays every operation above
    /// the commit's local checkpoint into Lucene. Answers the shard and how
    /// many operations it replayed.
    ///
    /// # Errors
    ///
    /// A commit missing a key Java's engine requires, a translog that is
    /// not the commit's, or an operation that does not apply.
    pub fn open(
        dir: &'d dyn Directory,
        disk: Arc<dyn TranslogDisk>,
        mapping: Arc<Mapping>,
        primary_term: i64,
        clock: Clock<'d>,
    ) -> Result<(Self, u64), EngineError> {
        let (mut writer, _) = open_writer(dir, &mapping).map_err(EngineError::Engine)?;
        let data = writer.live_commit_data();
        let text = |key: &str| -> Result<String, EngineError> {
            data.iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
                .ok_or_else(|| EngineError::Corrupted(format!("the commit has no [{key}]")))
        };
        let number = |key: &str| -> Result<i64, EngineError> {
            text(key)?
                .parse::<i64>()
                .map_err(|e| EngineError::Corrupted(format!("[{key}] does not read: {e}")))
        };
        let translog_uuid = text(TRANSLOG_UUID_KEY)?;
        let history_uuid = text(HISTORY_UUID_KEY)?;
        let local_checkpoint = number(LOCAL_CHECKPOINT_KEY)?;
        let max_seq_no = number(MAX_SEQ_NO_KEY)?;
        let max_unsafe_auto_id_timestamp = number(MAX_UNSAFE_AUTO_ID_TIMESTAMP_KEY)?;
        // Older commits may lack it; Java then starts from 0.
        let min_retained_seq_no = number(MIN_RETAINED_SEQ_NO_KEY).unwrap_or(0);
        let global_checkpoint = read_global_checkpoint(disk.as_ref(), &translog_uuid)?;
        let global_checkpoint = Arc::new(AtomicI64::new(global_checkpoint));
        let policy = Arc::new(CombinedDeletionPolicy::new(
            &translog_uuid,
            Arc::clone(&global_checkpoint),
        ));
        // Runs the policy over the commits found (`onInit`).
        writer
            .set_index_deletion_policy(Arc::clone(&policy) as _)
            .map_err(|e| EngineError::Engine(e.to_string()))?;
        let mut translog = Translog::open(disk, &translog_uuid, primary_term, DEFAULT_BUFFER_SIZE)?;
        translog
            .deletion_policy()
            .set_local_checkpoint_of_safe_commit(policy.safe_local_checkpoint())?;
        let tracker = LocalCheckpointTracker::new(max_seq_no, local_checkpoint)
            .map_err(EngineError::Corrupted)?;
        let shard =
            Shard::new(dir, writer, mapping, primary_term, clock).map_err(EngineError::Engine)?;
        let mut opened = LocalShard {
            shard,
            translog,
            tracker,
            history_uuid,
            global_checkpoint,
            policy,
            max_unsafe_auto_id_timestamp,
            min_retained_seq_no,
            committed_local_checkpoint: local_checkpoint,
            committed_max_seq_no: max_seq_no,
        };
        let point = opened.point();
        opened.shard.set_commit_point(Some(point));
        let replayed = opened.recover_from_translog(local_checkpoint)?;
        Ok((opened, replayed))
    }

    /// `recoverFromTranslog`: every operation above `local_checkpoint`,
    /// applied as a replica applies one, and marked processed and
    /// persisted (it is in the translog already).
    fn recover_from_translog(&mut self, local_checkpoint: i64) -> Result<u64, EngineError> {
        let mut snapshot =
            self.translog
                .snapshot(local_checkpoint.saturating_add(1), i64::MAX, false)?;
        let mut replayed = 0u64;
        while let Some(op) = snapshot.next()? {
            let seq_no = op.seq_no();
            self.apply_to_lucene(&op)?;
            self.tracker.mark_seq_no_as_processed(seq_no);
            self.tracker.mark_seq_no_as_persisted(seq_no);
            replayed = replayed.saturating_add(1);
        }
        if replayed > 0 {
            self.flush(true)?;
        }
        Ok(replayed)
    }
}
