//! Making a new stock shard and opening one that exists, as
//! `Store.createEmpty` with `Translog.createEmptyTranslog` and the
//! `InternalEngine` constructor with `recoverFromTranslog` do.

use std::sync::Arc;
use std::sync::atomic::AtomicI64;

use lucene_index::index_file_deleter::list_commits;

use lucene_store::Directory;
use oss_doc::mapping::Mapping;
use oss_shard_engine::ids::new_id;
use oss_shard_engine::knn::open_writer;
use oss_shard_engine::seq_nos_above;
use oss_shard_engine::{
    CommitPoint, HISTORY_UUID_KEY, LOCAL_CHECKPOINT_KEY, MAX_SEQ_NO_KEY,
    MAX_UNSAFE_AUTO_ID_TIMESTAMP_KEY, MIN_RETAINED_SEQ_NO_KEY, Shard, TRANSLOG_UUID_KEY,
};

use super::deletion_policy::{index_of_kept_commits, user_value};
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
        let files = dir
            .list_all()
            .map_err(|e| EngineError::Engine(e.to_string()))?;
        if files.iter().any(|f| f.starts_with("segments")) {
            return Err(EngineError::Corrupted(
                "a new shard's directory already holds a commit".to_owned(),
            ));
        }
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

    /// Opens the shard `dir` and `disk` hold: rolls Lucene back to the safe
    /// commit if a newer one holds operations above the persisted global
    /// checkpoint (`trimUnsafeCommits`), reads its user data, opens the
    /// translog it names, marks what Lucene holds above its local
    /// checkpoint as processed (`restoreVersionMapAndCheckpointTracker`),
    /// and replays every other operation above it. Answers the shard and
    /// how many operations it replayed into Lucene.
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
        let mut opened = Self::open_skipping_translog(dir, disk, mapping, primary_term, clock)?;
        let local_checkpoint = opened.flushed_local_checkpoint;
        let replayed = opened.recover_from_translog(local_checkpoint, i64::MAX)?;
        Ok((opened, replayed))
    }

    /// [`LocalShard::open`] replaying the translog only up to the global
    /// checkpoint it persisted: a replica reopens so when a newer primary
    /// appears (`IndexShard.resetEngineToGlobalCheckpoint`), the operations
    /// above it left for the new primary's resync to replace. The caller
    /// syncs and flushes first, as Java does, so the translog holds the
    /// checkpoint and the commits above it are rolled back.
    ///
    /// # Errors
    ///
    /// As [`LocalShard::open`], and no commit at or below the checkpoint.
    pub fn open_at_global_checkpoint(
        dir: &'d dyn Directory,
        disk: Arc<dyn TranslogDisk>,
        mapping: Arc<Mapping>,
        primary_term: i64,
        clock: Clock<'d>,
    ) -> Result<(Self, u64), EngineError> {
        let mut opened = Self::open_skipping_translog(dir, disk, mapping, primary_term, clock)?;
        let (local_checkpoint, upto) = (opened.flushed_local_checkpoint, opened.global_checkpoint);
        let replayed = opened.recover_from_translog(local_checkpoint, upto)?;
        let max_seq_no = opened.tracker.max_seq_no();
        if max_seq_no > upto {
            // No commit at or below the checkpoint was kept: what is above
            // it stays, and a resync's operations at those numbers would be
            // skipped as processed, so the copy must recover instead.
            return Err(EngineError::Corrupted(format!(
                "no commit at or below the global checkpoint [{upto}]: max seq no [{max_seq_no}]"
            )));
        }
        Ok((opened, replayed))
    }

    /// [`LocalShard::open`] without replaying the translog
    /// (`openEngineAndSkipTranslogRecovery`): a recovery target, whose
    /// operations come from the source, opens so.
    ///
    /// # Errors
    ///
    /// As [`LocalShard::open`].
    pub fn open_skipping_translog(
        dir: &'d dyn Directory,
        disk: Arc<dyn TranslogDisk>,
        mapping: Arc<Mapping>,
        primary_term: i64,
        clock: Clock<'d>,
    ) -> Result<Self, EngineError> {
        trim_unsafe_commits(dir, disk.as_ref())?;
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
        // Older commits lack it; Java then starts from 0.
        let min_retained_seq_no = if data.iter().any(|(k, _)| k == MIN_RETAINED_SEQ_NO_KEY) {
            number(MIN_RETAINED_SEQ_NO_KEY)?
        } else {
            0
        };
        let global_checkpoint = read_global_checkpoint(disk.as_ref(), &translog_uuid)?;
        let synced_global_checkpoint = Arc::new(AtomicI64::new(global_checkpoint));
        let policy = Arc::new(CombinedDeletionPolicy::new(
            &translog_uuid,
            Arc::clone(&synced_global_checkpoint),
        ));
        // Runs the policy over the commits found (`onInit`).
        writer
            .set_index_deletion_policy(Arc::clone(&policy) as _)
            .map_err(|e| EngineError::Engine(e.to_string()))?;
        let mut translog = Translog::open(disk, &translog_uuid, primary_term, DEFAULT_BUFFER_SIZE)?;
        translog
            .deletion_policy()
            .set_local_checkpoint_of_safe_commit(policy.safe_local_checkpoint())?;
        translog.set_global_checkpoint(global_checkpoint);
        let mut tracker = LocalCheckpointTracker::new(max_seq_no, local_checkpoint)
            .map_err(EngineError::Corrupted)?;
        if max_seq_no > local_checkpoint {
            // A replica's gap, or a refresh's commit of operations a sync
            // never reached: what Lucene holds is processed, and persisted
            // as Lucene's commit made it durable.
            seq_nos_above(dir, local_checkpoint, |seq_no| {
                tracker.mark_seq_no_as_processed(seq_no);
                tracker.mark_seq_no_as_persisted(seq_no);
            })
            .map_err(EngineError::Corrupted)?;
        }
        let shard =
            Shard::new(dir, writer, mapping, primary_term, clock).map_err(EngineError::Engine)?;
        let mut opened = LocalShard {
            shard,
            translog,
            tracker,
            history_uuid,
            global_checkpoint,
            synced_global_checkpoint,
            policy,
            max_unsafe_auto_id_timestamp,
            min_retained_seq_no,
            flushed_local_checkpoint: local_checkpoint,
            dirty: false,
            failed: None,
            history_holds: std::collections::BTreeMap::new(),
        };
        let point = opened.point();
        opened.shard.set_commit_point(Some(point));
        Ok(opened)
    }

    /// `recoverFromTranslog`: every operation above `local_checkpoint` and
    /// up to `upto` not processed yet, applied as a replica applies one, and
    /// marked processed and persisted (it is in the translog already); a
    /// flush after, when any was replayed.
    pub(crate) fn recover_from_translog(
        &mut self,
        local_checkpoint: i64,
        upto: i64,
    ) -> Result<u64, EngineError> {
        if upto <= local_checkpoint {
            return Ok(0);
        }
        let mut snapshot =
            self.translog
                .snapshot(local_checkpoint.saturating_add(1), upto, false)?;
        let mut replayed = 0u64;
        while let Some(op) = snapshot.next()? {
            let seq_no = op.seq_no();
            self.tracker.advance_max_seq_no(seq_no);
            if !self.tracker.has_processed(seq_no) {
                self.dirty = true;
                self.apply_to_lucene(&op)?;
                replayed = replayed.saturating_add(1);
            }
            self.tracker.mark_seq_no_as_processed(seq_no);
            self.tracker.mark_seq_no_as_persisted(seq_no);
        }
        if replayed > 0 {
            self.flush(true)?;
        }
        Ok(replayed)
    }
}

/// `Store.trimUnsafeCommits`: when commits newer than the safe one (by the
/// global checkpoint the translog persisted) exist, removes them, newest
/// first, so the writer opens the safe one and the translog replays the
/// rest. A crash part way leaves fewer of them, and the next open goes on.
///
/// Java instead commits a copy of the safe commit as the newest; deleting
/// lets a later commit reuse a removed generation number, which nothing
/// here pins commits by yet (snapshots and peer recovery will).
fn trim_unsafe_commits(dir: &dyn Directory, disk: &dyn TranslogDisk) -> Result<(), EngineError> {
    let commits = list_commits(dir).map_err(|e| EngineError::Corrupted(e.to_string()))?;
    let Some(newest) = commits.last() else {
        return Ok(());
    };
    let Some(translog_uuid) = user_value(newest, TRANSLOG_UUID_KEY) else {
        return Err(EngineError::Corrupted(format!(
            "the commit has no [{TRANSLOG_UUID_KEY}]"
        )));
    };
    let global_checkpoint = read_global_checkpoint(disk, translog_uuid)?;
    let safe = index_of_kept_commits(&commits, translog_uuid, global_checkpoint)
        .map_err(|e| EngineError::Corrupted(e.to_string()))?;
    let unsafe_commits = commits.get(safe.saturating_add(1)..).unwrap_or_default();
    if unsafe_commits.is_empty() {
        return Ok(());
    }
    for commit in unsafe_commits.iter().rev() {
        dir.delete_file(commit.segments_file_name())
            .map_err(|e| EngineError::Engine(e.to_string()))?;
    }
    dir.sync_meta_data()
        .map_err(|e| EngineError::Engine(e.to_string()))
}
