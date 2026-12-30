//! `Translog` and `LocalTranslog`: the generations of one shard's
//! translog, opened from `translog.ckp`, with an open generation taking
//! operations.

use std::sync::Arc;

use super::checkpoint::Checkpoint;
use super::deletion::{DeletionPolicy, GenerationInfo};
use super::disk::{OpenMode, TranslogDisk};
use super::error::TranslogError;
use super::operation::Operation;
use super::reader::GenerationReader;
use super::recovery::{copy_checkpoint_to, read_checkpoint, recover_from_files};
use super::writer::GenerationWriter;
use super::{CHECKPOINT_FILE_NAME, Location, checkpoint_file_name, generation_file_name};

#[path = "translog_read.rs"]
mod read;

/// `TranslogConfig.DEFAULT_BUFFER_SIZE`: operations a writer holds before
/// writing them out unsynced.
pub const DEFAULT_BUFFER_SIZE: usize = 1 << 20;
/// `TranslogConfig.EMPTY_TRANSLOG_BUFFER_SIZE`.
const EMPTY_TRANSLOG_BUFFER_SIZE: usize = 10;

/// A shard's translog.
pub struct Translog {
    disk: Arc<dyn TranslogDisk>,
    translog_uuid: String,
    /// Closed generations, oldest first.
    readers: Vec<GenerationReader>,
    current: GenerationWriter,
    global_checkpoint: i64,
    primary_term: i64,
    buffer_size: usize,
    policy: DeletionPolicy,
    /// Sequence numbers made durable by syncs a caller did not see (a roll, a
    /// trim, a snapshot), reported by the next [`Translog::sync`].
    persisted: Vec<i64>,
    failed: bool,
}

impl std::fmt::Debug for Translog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Translog")
            .field("translog_uuid", &self.translog_uuid)
            .field("readers", &self.readers)
            .field("current", &self.current.generation())
            .finish_non_exhaustive()
    }
}

impl Translog {
    /// `Translog.createEmptyTranslog`: a translog of one empty generation,
    /// `generation`, in a directory that holds no `translog.ckp`.
    ///
    /// # Errors
    ///
    /// [`TranslogError::Io`] when the disk fails or a translog is already
    /// there.
    pub fn create_empty(
        disk: &dyn TranslogDisk,
        translog_uuid: &str,
        initial_global_checkpoint: i64,
        primary_term: i64,
        generation: i64,
    ) -> Result<(), TranslogError> {
        if translog_uuid.is_empty() || primary_term < 0 {
            return Err(TranslogError::Refused(
                "a translog needs a UUID and a non-negative term".to_owned(),
            ));
        }
        let checkpoint = Checkpoint::empty(0, generation, initial_global_checkpoint, generation);
        let file = disk.open(CHECKPOINT_FILE_NAME, OpenMode::CreateNew)?;
        file.write_at(0, &checkpoint.encode())?;
        file.sync()?;
        disk.sync_dir()?;
        GenerationWriter::create(
            disk,
            translog_uuid,
            generation,
            primary_term,
            generation,
            initial_global_checkpoint,
            EMPTY_TRANSLOG_BUFFER_SIZE,
        )?;
        Ok(())
    }

    /// Removes the translog `disk` holds, if any, before
    /// [`Translog::create_empty`] makes a new one there (`IOUtils.rm` of the
    /// translog directory in `createEmptyTranslog`): every `translog*` file,
    /// read or not, so a damaged translog is no obstacle. The checkpoint goes
    /// last, so a crash part way leaves either it or no translog.
    ///
    /// # Errors
    ///
    /// [`TranslogError::Io`] when the disk fails.
    pub fn remove(disk: &dyn TranslogDisk) -> Result<(), TranslogError> {
        // LIST: the shard's local translog directory, once per file-based
        // recovery; no object store behind it.
        let names = disk.list()?;
        for name in names
            .iter()
            .filter(|n| n.starts_with("translog") && n.as_str() != CHECKPOINT_FILE_NAME)
        {
            disk.remove(name)?;
        }
        disk.remove(CHECKPOINT_FILE_NAME)?;
        disk.sync_dir()?;
        Ok(())
    }

    /// `LocalTranslog`'s constructor: recovers every generation from the
    /// checkpoint's minimum to its generation, then opens the next one,
    /// written in `primary_term`.
    ///
    /// # Errors
    ///
    /// [`TranslogError::Corrupted`] for a damaged checkpoint, a missing
    /// generation, another translog's file, or a commit checkpoint that
    /// disagrees; [`TranslogError::Refused`] for a term below a recovered
    /// generation's.
    pub fn open(
        disk: Arc<dyn TranslogDisk>,
        translog_uuid: &str,
        primary_term: i64,
        buffer_size: usize,
    ) -> Result<Self, TranslogError> {
        let checkpoint = read_checkpoint(disk.as_ref())?;
        let next = generation_file_name(checkpoint.generation.saturating_add(1));
        // A crash after copying the commit checkpoint but before the new
        // generation was baked into translog.ckp leaves that file behind.
        if disk.exists(&checkpoint_file_name(checkpoint.generation))? {
            disk.remove(&next)?;
        }
        let readers = recover_from_files(disk.as_ref(), checkpoint, translog_uuid)?;
        if let Some(newer) = readers
            .iter()
            .find(|r| r.header.primary_term > primary_term)
        {
            return Err(TranslogError::Refused(format!(
                "primary terms go backwards: current [{primary_term}], {} has [{}]",
                newer.name, newer.header.primary_term
            )));
        }
        let min_file_generation = readers
            .first()
            .map_or(checkpoint.generation, GenerationReader::generation);
        let current = GenerationWriter::create(
            disk.as_ref(),
            translog_uuid,
            checkpoint.generation.saturating_add(1),
            primary_term,
            min_file_generation,
            checkpoint.global_checkpoint,
            buffer_size,
        )?;
        Ok(Self {
            disk,
            translog_uuid: translog_uuid.to_owned(),
            readers,
            current,
            global_checkpoint: checkpoint.global_checkpoint,
            primary_term,
            buffer_size,
            policy: DeletionPolicy::default(),
            persisted: Vec::new(),
            failed: false,
        })
    }

    /// The translog's UUID.
    pub fn translog_uuid(&self) -> &str {
        &self.translog_uuid
    }

    /// The open generation.
    pub fn current_generation(&self) -> i64 {
        self.current.generation()
    }

    /// `getMinFileGeneration`: the oldest generation still on disk.
    pub fn min_file_generation(&self) -> i64 {
        self.readers
            .first()
            .map_or(self.current.generation(), GenerationReader::generation)
    }

    /// The deletion policy [`Self::trim_unreferenced_readers`] follows.
    pub fn deletion_policy(&mut self) -> &mut DeletionPolicy {
        &mut self.policy
    }

    /// The global checkpoint the next sync writes.
    pub fn set_global_checkpoint(&mut self, global_checkpoint: i64) {
        self.global_checkpoint = global_checkpoint;
    }

    /// The primary term the next generation is opened in; it never goes
    /// backwards.
    ///
    /// # Errors
    ///
    /// [`TranslogError::Refused`] for a lower term.
    pub fn set_primary_term(&mut self, primary_term: i64) -> Result<(), TranslogError> {
        if primary_term < self.primary_term {
            return Err(TranslogError::Refused(format!(
                "primary term can't go backwards: current [{}] new [{primary_term}]",
                self.primary_term
            )));
        }
        self.primary_term = primary_term;
        Ok(())
    }

    fn ensure_open(&self) -> Result<(), TranslogError> {
        if self.failed {
            Err(TranslogError::Closed)
        } else {
            Ok(())
        }
    }

    /// Runs a step that writes; a disk failure in it closes the translog, as
    /// Java's tragic exception does. A refusal (a bad argument) does not.
    fn tragic<T>(
        &mut self,
        step: impl FnOnce(&mut Self) -> Result<T, TranslogError>,
    ) -> Result<T, TranslogError> {
        self.ensure_open()?;
        let out = step(self);
        if matches!(out, Err(TranslogError::Io(_))) {
            self.failed = true;
        }
        out
    }

    /// As [`Self::tragic`] for a step that changes the generations (roll,
    /// trims): any failure in it closes the translog, since it may have
    /// stopped halfway, as Java treats every exception there.
    fn tragic_any<T>(
        &mut self,
        step: impl FnOnce(&mut Self) -> Result<T, TranslogError>,
    ) -> Result<T, TranslogError> {
        self.ensure_open()?;
        let out = step(self);
        if out.is_err() {
            self.failed = true;
        }
        out
    }

    /// Syncs, keeping the sequence numbers it made durable for the next
    /// [`Self::sync`] to report.
    fn sync_inner(&mut self) -> Result<(), TranslogError> {
        let durable = self.tragic(|t| {
            let min = t.min_file_generation();
            t.current.sync(t.global_checkpoint, min)
        })?;
        // ALLOC: the sequence numbers already held unsynced, moved here.
        self.persisted.extend(durable);
        Ok(())
    }

    /// `Translog.add`: buffers `op` in the open generation. It is durable
    /// after the next [`Self::sync`].
    ///
    /// # Errors
    ///
    /// [`TranslogError::Refused`] for a term above the open generation's or
    /// an unassigned sequence number after assigned ones.
    pub fn add(&mut self, op: &Operation) -> Result<Location, TranslogError> {
        self.ensure_open()?;
        if op.primary_term() > self.current.primary_term() {
            return Err(TranslogError::Refused(format!(
                "Operation term is newer than the current term; current term[{}], operation term[{}]",
                self.current.primary_term(),
                op.primary_term()
            )));
        }
        self.tragic(|t| t.current.add(op))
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

    /// `syncNeeded`.
    pub fn sync_needed(&self) -> bool {
        self.current
            .sync_needed(self.global_checkpoint, self.min_file_generation())
    }

    /// `Translog.rollGeneration`: closes the open generation, keeps its
    /// checkpoint as `translog-<gen>.ckp`, and opens the next one in the
    /// current primary term. Nothing happens for an empty generation of the
    /// same term.
    ///
    /// # Errors
    ///
    /// [`TranslogError::Io`], after which the translog is closed.
    pub fn roll_generation(&mut self) -> Result<(), TranslogError> {
        self.sync_inner()?;
        if self.current.total_operations() == 0 && self.primary_term == self.current.primary_term()
        {
            return Ok(());
        }
        self.tragic_any(|t| {
            let closed = t.current.synced_view();
            let generation = closed.generation();
            copy_checkpoint_to(t.disk.as_ref(), &checkpoint_file_name(generation))?;
            let min = t
                .readers
                .first()
                .map_or(generation, GenerationReader::generation);
            let next = GenerationWriter::create(
                t.disk.as_ref(),
                &t.translog_uuid,
                generation.saturating_add(1),
                t.primary_term,
                min,
                t.global_checkpoint,
                t.buffer_size,
            )?;
            t.readers.push(closed);
            t.current = next;
            Ok(())
        })
    }

    /// `Translog.trimOperations`: in every closed generation of a term below
    /// `below_term`, drops the operations above `above_seq_no` by rewriting
    /// its checkpoint.
    ///
    /// # Errors
    ///
    /// [`TranslogError::Refused`] when the open generation's term is below
    /// `below_term`; [`TranslogError::Io`], after which the translog is
    /// closed.
    pub fn trim_operations(
        &mut self,
        below_term: i64,
        above_seq_no: i64,
    ) -> Result<(), TranslogError> {
        self.ensure_open()?;
        if above_seq_no < crate::seqno::NO_OPS_PERFORMED {
            return Err(TranslogError::Refused(format!(
                "aboveSeqNo has to be a valid sequence number, got [{above_seq_no}]"
            )));
        }
        if self.current.primary_term() < below_term {
            return Err(TranslogError::Refused(format!(
                "Trimming the translog can only be done for terms lower than the current one. Trim requested for term [ {below_term} ] , current is [ {} ]",
                self.current.primary_term()
            )));
        }
        self.tragic_any(|t| {
            for reader in &mut t.readers {
                let c = reader.checkpoint;
                let trim = reader.header.primary_term < below_term
                    && (above_seq_no < c.trimmed_above_seq_no
                        || (above_seq_no < c.max_seq_no
                            && c.trimmed_above_seq_no == crate::seqno::UNASSIGNED_SEQ_NO));
                if trim {
                    let trimmed = Checkpoint {
                        trimmed_above_seq_no: above_seq_no,
                        ..c
                    };
                    let file = t
                        .disk
                        .open(&checkpoint_file_name(c.generation), OpenMode::Write)?;
                    file.write_at(0, &trimmed.encode())?;
                    file.sync()?;
                    t.disk.sync_dir()?;
                    reader.checkpoint = trimmed;
                }
            }
            Ok(())
        })
    }

    /// `sizeInBytesByMinGen`: the bytes of every generation from
    /// `min_generation` on, the open one's unsynced operations included.
    pub fn size_in_bytes_by_min_gen(&self, min_generation: i64) -> u64 {
        let closed = self
            .readers
            .iter()
            .filter(|r| r.generation() >= min_generation)
            .map(|r| u64::try_from(r.checkpoint.offset).unwrap_or(0))
            .fold(0_u64, u64::saturating_add);
        let open = if self.current.generation() >= min_generation {
            self.current.size_in_bytes()
        } else {
            0
        };
        closed.saturating_add(open)
    }

    /// The open generation's bytes, its unsynced operations included
    /// (`TranslogWriter.sizeInBytes`).
    pub fn current_size_in_bytes(&self) -> u64 {
        self.current.size_in_bytes()
    }

    /// `minGenerationForSeqNo`: the oldest generation holding an operation
    /// at or above `seq_no`.
    pub fn min_generation_for_seq_no(&self, seq_no: i64) -> i64 {
        self.readers
            .iter()
            .filter(|r| seq_no <= r.checkpoint.max_effective_seq_no())
            .map(GenerationReader::generation)
            .fold(self.current.generation(), i64::min)
    }

    /// `Translog.trimUnreferencedReaders`: deletes the closed generations the
    /// deletion policy no longer needs, oldest first, each after a sync
    /// that moves `translog.ckp`'s minimum generation past it.
    ///
    /// # Errors
    ///
    /// [`TranslogError::Io`], after which the translog is closed. A closed
    /// translog deletes nothing and answers `Ok`, as Java's does.
    pub fn trim_unreferenced_readers(&mut self) -> Result<(), TranslogError> {
        if self.failed {
            return Ok(());
        }
        let infos: Vec<GenerationInfo> = self
            .readers
            .iter()
            .map(|r| GenerationInfo {
                generation: r.generation(),
                size_in_bytes: u64::try_from(r.checkpoint.offset).unwrap_or(0),
            })
            .collect();
        let writer = GenerationInfo {
            generation: self.current.generation(),
            size_in_bytes: self.current.size_in_bytes(),
        };
        let by_policy = self.policy.min_generation_required(&infos, writer);
        let by_commit = self.min_generation_for_seq_no(
            self.policy
                .local_checkpoint_of_safe_commit()
                .saturating_add(1),
        );
        let min_referenced = by_policy.min(by_commit);
        if min_referenced == self.min_file_generation() {
            return Ok(());
        }
        self.sync_inner()?;
        self.tragic_any(|t| {
            while t
                .readers
                .first()
                .is_some_and(|r| r.generation() < min_referenced)
            {
                let reader = t.readers.remove(0);
                let min = t.min_file_generation();
                let durable = t.current.sync(t.global_checkpoint, min)?;
                // ALLOC: the sequence numbers already held unsynced, moved here.
                t.persisted.extend(durable);
                t.disk.remove(&reader.name)?;
                t.disk.remove(&checkpoint_file_name(reader.generation()))?;
            }
            // Java leaves the removals to the file system: a power loss could
            // bring back all but the newest, which recovery never removes.
            t.disk.sync_dir()?;
            Ok(())
        })
    }

    /// `Translog.close`: syncs. Dropping without it loses what was not
    /// synced, as a crash would.
    ///
    /// # Errors
    ///
    /// As [`Self::sync`].
    pub fn close(mut self) -> Result<(), TranslogError> {
        self.sync_inner()
    }
}
