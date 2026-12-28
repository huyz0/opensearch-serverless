//! The recovering copy's half of a peer recovery, ported from
//! `indices/recovery/RecoveryTarget.java`, `PeerRecoveryTargetService`'s
//! start request and `IndexShard.recoverLocallyUpToGlobalCheckpoint` at
//! 3.10.0.
//!
//! Before asking the source, the target replays its own translog up to the
//! global checkpoint it persisted and asks from its safe commit on
//! ([`starting_seq_no`]), sending its last commit's files
//! ([`start_metadata`]). Then the source drives a [`RecoveryTarget`]: the
//! files it will send and the target keeps (`files_info`), their chunks,
//! the commit to keep (`clean_files`), opening the engine
//! (`prepare_for_translog`), operations past the commit, and the final
//! global checkpoint (`finalize`). A sequence-number based recovery skips
//! the three file steps.

use std::sync::Arc;

use lucene_store::Directory;
use oss_doc::mapping::Mapping;
use oss_shard_engine::TRANSLOG_UUID_KEY;
use oss_shard_engine::ids::new_id;
use oss_shard_engine::knn::open_writer;
use oss_stock_wire::gateway::store::{MetadataSnapshot, StoreFileMetadata};

use super::files::MultiFileWriter;
use super::metadata::{is_same, last_commit_metadata, recovery_diff};
use crate::engine::{Clock, EngineError, LocalShard, find_safe_commit};
use crate::seqno::UNASSIGNED_SEQ_NO;
use crate::translog::{Operation, Translog, TranslogDisk, read_global_checkpoint};

/// `IndexWriter.WRITE_LOCK_NAME`: the one file `cleanupAndVerify` keeps
/// although no commit names it.
const WRITE_LOCK: &str = "write.lock";

/// `recoverLocallyUpToGlobalCheckpoint`: the sequence number the target
/// asks the source to start from. Replays the local translog up to the
/// persisted global checkpoint (only when `replay`: Java skips it for a
/// closed or write-blocked index), then answers the safe commit's local
/// checkpoint plus one; [`UNASSIGNED_SEQ_NO`] when there is no commit, no
/// translog, no safe commit, or the replay fails.
pub fn starting_seq_no<'d>(
    dir: &'d dyn Directory,
    disk: Arc<dyn TranslogDisk>,
    mapping: Arc<Mapping>,
    primary_term: i64,
    clock: Clock<'d>,
    replay: bool,
) -> i64 {
    let Ok(Some(md)) = last_commit_metadata(dir) else {
        return UNASSIGNED_SEQ_NO;
    };
    let Some(translog_uuid) = user_value(&md, TRANSLOG_UUID_KEY) else {
        return UNASSIGNED_SEQ_NO;
    };
    let Ok(global_checkpoint) = read_global_checkpoint(disk.as_ref(), translog_uuid) else {
        return UNASSIGNED_SEQ_NO;
    };
    let Ok(Some((local_checkpoint, _))) = find_safe_commit(dir, global_checkpoint) else {
        return UNASSIGNED_SEQ_NO;
    };
    if local_checkpoint == global_checkpoint || !replay {
        return local_checkpoint.saturating_add(1);
    }
    let replayed = LocalShard::open_skipping_translog(dir, disk, mapping, primary_term, clock)
        .and_then(|mut shard| shard.recover_from_translog(local_checkpoint, global_checkpoint));
    if replayed.is_err() {
        return UNASSIGNED_SEQ_NO;
    }
    // The replay's flush may have made a newer safe commit.
    match find_safe_commit(dir, global_checkpoint) {
        Ok(Some((local_checkpoint, _))) => local_checkpoint.saturating_add(1),
        _ => UNASSIGNED_SEQ_NO,
    }
}

/// `getStartRecoveryRequest`'s files: the last commit's metadata and the
/// starting sequence number, or an empty snapshot and
/// [`UNASSIGNED_SEQ_NO`] when the directory holds no commit, its files do
/// not read, or the translog the commit names is not there.
pub fn start_metadata(
    dir: &dyn Directory,
    disk: &dyn TranslogDisk,
    starting_seq_no: i64,
) -> (MetadataSnapshot, i64) {
    let empty = (MetadataSnapshot::default(), UNASSIGNED_SEQ_NO);
    let Ok(Some(md)) = last_commit_metadata(dir) else {
        return empty;
    };
    let readable = user_value(&md, TRANSLOG_UUID_KEY)
        .is_some_and(|uuid| read_global_checkpoint(disk, uuid).is_ok());
    if !readable {
        return empty;
    }
    (md, starting_seq_no)
}

/// Where a recovery target is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Taking files.
    Files,
    /// Files kept and checked, the engine not open.
    Cleaned,
    /// The engine open, taking operations.
    Translog,
    /// Finalized: the shard is ready to hand over.
    Done,
}

/// The recovering copy: writes the files and operations a source sends
/// into its directory and translog.
pub struct RecoveryTarget<'d> {
    dir: &'d dyn Directory,
    disk: Arc<dyn TranslogDisk>,
    mapping: Arc<Mapping>,
    primary_term: i64,
    clock: Option<Clock<'d>>,
    files: MultiFileWriter<'d>,
    shard: Option<LocalShard<'d>>,
    stage: Stage,
}

impl std::fmt::Debug for RecoveryTarget<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecoveryTarget")
            .field("stage", &self.stage)
            .field("files", &self.files)
            .finish_non_exhaustive()
    }
}

impl<'d> RecoveryTarget<'d> {
    /// A target writing into `dir` and `disk`, whose temporary files are
    /// named after `recovery_id`, which holds at most `pending_limit` bytes
    /// of chunks ahead of their file's position, and whose engine opens in
    /// `primary_term`.
    pub fn new(
        dir: &'d dyn Directory,
        disk: Arc<dyn TranslogDisk>,
        mapping: Arc<Mapping>,
        primary_term: i64,
        clock: Clock<'d>,
        recovery_id: &str,
        pending_limit: usize,
    ) -> Self {
        Self {
            dir,
            disk,
            mapping,
            primary_term,
            clock: Some(clock),
            files: MultiFileWriter::new(dir, format!("recovery.{recovery_id}."), pending_limit),
            shard: None,
            stage: Stage::Files,
        }
    }

    /// `receiveFileInfo`: the files the source will send and those the
    /// target keeps. Checked only for order: the chunks name their files.
    ///
    /// # Errors
    ///
    /// After `clean_files` or `prepare_for_translog`.
    pub fn files_info(&mut self) -> Result<(), EngineError> {
        self.expect(Stage::Files, "filesInfo")
    }

    /// `writeFileChunk`: `content` at `position` of the file `md`.
    ///
    /// # Errors
    ///
    /// Out of order, or as [`MultiFileWriter::write_chunk`].
    pub fn file_chunk(
        &mut self,
        md: &StoreFileMetadata,
        position: u64,
        content: Vec<u8>,
        last: bool,
    ) -> Result<(), EngineError> {
        self.expect(Stage::Files, "file_chunk")?;
        self.files.write_chunk(md, position, content, last)
    }

    /// `cleanFiles`: the received files over their names, every file the
    /// source's commit `snapshot` does not name deleted, what remains
    /// checked against `snapshot`, a new empty translog at
    /// `global_checkpoint`, and the commit pointed at it. A corrupt result
    /// empties the directory.
    ///
    /// # Errors
    ///
    /// Out of order, a file not complete, the directory failing, or the
    /// kept files not the source's.
    pub fn clean_files(
        &mut self,
        snapshot: &MetadataSnapshot,
        global_checkpoint: i64,
    ) -> Result<(), EngineError> {
        self.expect(Stage::Files, "clean_files")?;
        let cleaned = self.clean(snapshot, global_checkpoint);
        if let Err(EngineError::Corrupted(_)) = &cleaned {
            // `Lucene.cleanLuceneIndex`: a corrupt copy is not kept.
            if let Ok(names) = self.dir.list_all() {
                for name in names.iter().filter(|n| n.as_str() != WRITE_LOCK) {
                    let _ = self.dir.delete_file(name);
                }
            }
        }
        cleaned?;
        self.stage = Stage::Cleaned;
        Ok(())
    }

    fn clean(
        &mut self,
        snapshot: &MetadataSnapshot,
        global_checkpoint: i64,
    ) -> Result<(), EngineError> {
        self.files.rename_all()?;
        let keep: std::collections::HashSet<&str> =
            snapshot.files.iter().map(|f| f.name.as_str()).collect();
        for name in self.dir.list_all().map_err(engine)? {
            if name == WRITE_LOCK || keep.contains(name.as_str()) {
                continue;
            }
            if let Err(e) = self.dir.delete_file(&name)
                && (name.starts_with("segments") || name.starts_with("corrupted_"))
            {
                return Err(EngineError::Engine(format!(
                    "Can't delete {name} - cleanup failed: {e}"
                )));
            }
        }
        self.dir.sync_meta_data().map_err(engine)?;
        let local = last_commit_metadata(self.dir)?.unwrap_or_default();
        verify_after_cleanup(snapshot, &local)?;
        let translog_uuid = new_id().map_err(engine)?;
        Translog::remove(self.disk.as_ref())?;
        Translog::create_empty(
            self.disk.as_ref(),
            &translog_uuid,
            global_checkpoint,
            self.primary_term,
            1,
        )?;
        associate_with_new_translog(self.dir, &self.mapping, &translog_uuid)
    }

    /// `prepareForTranslogOperations`: opens the engine without replaying
    /// the translog.
    ///
    /// # Errors
    ///
    /// Out of order, or the shard not opening.
    pub fn prepare_for_translog(&mut self) -> Result<(), EngineError> {
        if !matches!(self.stage, Stage::Files | Stage::Cleaned) {
            return Err(self.order("prepare_translog"));
        }
        if self.stage == Stage::Files && self.files.started() {
            return Err(EngineError::Recovery(
                "prepare_translog after files were sent but not cleaned".to_owned(),
            ));
        }
        if !self.files.all_finished() {
            return Err(EngineError::Recovery(
                "prepare_translog with files part way".to_owned(),
            ));
        }
        let Some(clock) = self.clock.take() else {
            return Err(self.order("prepare_translog"));
        };
        let shard = LocalShard::open_skipping_translog(
            self.dir,
            Arc::clone(&self.disk),
            Arc::clone(&self.mapping),
            self.primary_term,
            clock,
        )?;
        self.shard = Some(shard);
        self.stage = Stage::Translog;
        Ok(())
    }

    /// `indexTranslogOperations`: the primary's auto-id timestamp, then
    /// each operation applied as a replica does, then synced. Answers the
    /// processed local checkpoint.
    ///
    /// # Errors
    ///
    /// Out of order, or an operation that does not apply.
    pub fn index_translog_ops(
        &mut self,
        operations: &[Operation],
        max_seen_auto_id_timestamp: i64,
    ) -> Result<i64, EngineError> {
        if self.stage != Stage::Translog {
            return Err(self.order("translog_ops"));
        }
        let shard = self.shard_mut()?;
        shard.update_max_unsafe_auto_id_timestamp(max_seen_auto_id_timestamp);
        for op in operations {
            shard.apply_operation(op)?;
        }
        shard.sync()?;
        Ok(shard.processed_checkpoint())
    }

    /// `finalizeRecovery`: the global checkpoint, synced; when
    /// `trim_above_seq_no` is assigned, the translog rolled and the
    /// operations of earlier terms above it dropped; a flush when
    /// operations are past the last commit.
    ///
    /// # Errors
    ///
    /// Out of order, or the shard failing.
    pub fn finalize(
        &mut self,
        global_checkpoint: i64,
        trim_above_seq_no: i64,
    ) -> Result<(), EngineError> {
        if self.stage != Stage::Translog {
            return Err(self.order("finalize"));
        }
        let shard = self.shard_mut()?;
        shard.set_global_checkpoint(global_checkpoint);
        shard.sync()?;
        if trim_above_seq_no != UNASSIGNED_SEQ_NO {
            shard.trim_operations_of_previous_terms(trim_above_seq_no)?;
        }
        if shard.has_uncommitted_operations() {
            shard.flush(true)?;
        }
        self.stage = Stage::Done;
        Ok(())
    }

    /// The recovered shard, once finalized.
    ///
    /// # Errors
    ///
    /// Before [`RecoveryTarget::finalize`].
    pub fn into_shard(mut self) -> Result<LocalShard<'d>, EngineError> {
        if self.stage != Stage::Done {
            return Err(self.order("hand over the shard"));
        }
        self.shard
            .take()
            .ok_or_else(|| self.order("hand over the shard"))
    }

    /// The engine once `prepare_for_translog` opened it, for what a
    /// recovering copy takes besides the source's requests: the primary's
    /// replicated writes and checkpoint syncs.
    pub fn engine(&mut self) -> Option<&mut LocalShard<'d>> {
        self.shard.as_mut()
    }

    fn shard_mut(&mut self) -> Result<&mut LocalShard<'d>, EngineError> {
        self.shard
            .as_mut()
            .ok_or_else(|| EngineError::Recovery("the engine is not open".to_owned()))
    }

    fn expect(&self, stage: Stage, step: &str) -> Result<(), EngineError> {
        if self.stage == stage {
            Ok(())
        } else {
            Err(self.order(step))
        }
    }

    fn order(&self, step: &str) -> EngineError {
        EngineError::Recovery(format!(
            "{step} out of order: the recovery is at {:?}",
            self.stage
        ))
    }
}

/// `Store.verifyAfterCleanup`: every file of the source's commit is in the
/// target and the same.
fn verify_after_cleanup(
    source: &MetadataSnapshot,
    local: &MetadataSnapshot,
) -> Result<(), EngineError> {
    let diff = recovery_diff(local, source);
    if diff.identical.len() == local.files.len() && local.files.len() == source.files.len() {
        return Ok(());
    }
    let missing: Vec<&str> = source
        .files
        .iter()
        .filter(|f| !local.files.iter().any(|l| l.name == f.name))
        .map(|f| f.name.as_str())
        .collect();
    if !missing.is_empty() {
        return Err(EngineError::Recovery(format!(
            "Files are missing on the recovery target: {missing:?}"
        )));
    }
    for remote in &source.files {
        if let Some(mine) = local.files.iter().find(|l| l.name == remote.name)
            && !is_same(mine, remote)
        {
            return Err(EngineError::Recovery(format!(
                "local version: {} ({} bytes, checksum {}) is different from remote version after recovery: {} bytes, checksum {}",
                mine.name, mine.length, mine.checksum, remote.length, remote.checksum
            )));
        }
    }
    Ok(())
}

/// `Store.associateIndexWithNewTranslog`: a commit of the same index whose
/// user data names `translog_uuid`.
fn associate_with_new_translog(
    dir: &dyn Directory,
    mapping: &Mapping,
    translog_uuid: &str,
) -> Result<(), EngineError> {
    let (mut writer, _) = open_writer(dir, mapping).map_err(EngineError::Engine)?;
    let mut data = writer.live_commit_data().to_vec();
    match data.iter_mut().find(|(k, _)| k == TRANSLOG_UUID_KEY) {
        Some((_, v)) if v == translog_uuid => {
            return Err(EngineError::Recovery(format!(
                "a new translog uuid can't be equal to existing one. got [{translog_uuid}]"
            )));
        }
        Some((_, v)) => *v = translog_uuid.to_owned(),
        None => data.push((TRANSLOG_UUID_KEY.to_owned(), translog_uuid.to_owned())),
    }
    writer.set_live_commit_data(data);
    writer.commit().map_err(engine)?;
    Ok(())
}

fn user_value<'m>(md: &'m MetadataSnapshot, key: &str) -> Option<&'m str> {
    md.commit_user_data
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

fn engine(e: impl std::fmt::Display) -> EngineError {
    EngineError::Engine(e.to_string())
}
