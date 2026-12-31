//! `TranslogWriter`: the open generation. Operations are buffered, written
//! when the buffer fills, and made durable by a sync, which fsyncs the file
//! and then rewrites `translog.ckp` in place (`super::sync`): the checkpoint
//! is what makes the operations part of the translog.

use std::sync::Arc;

use super::checkpoint::Checkpoint;
use super::disk::{OpenMode, TranslogDisk, TranslogFile};
use super::error::TranslogError;
use super::header::TranslogHeader;
use super::operation::Operation;
use super::reader::GenerationReader;
use super::sync::SyncGate;
use super::{CHECKPOINT_FILE_NAME, Location, generation_file_name};
use crate::seqno::{NO_OPS_PERFORMED, UNASSIGNED_SEQ_NO, max_seq_no, min_seq_no};

/// The open generation.
pub(crate) struct GenerationWriter {
    name: String,
    generation: i64,
    file: Arc<dyn TranslogFile>,
    checkpoint_file: Arc<dyn TranslogFile>,
    header: TranslogHeader,
    buffer: Vec<u8>,
    buffer_size: usize,
    /// Bytes of the file on disk: the header and every flushed operation.
    written: u64,
    /// Where the next operation goes: `written` plus the buffer.
    total_offset: u64,
    num_ops: i32,
    min_seq_no: i64,
    max_seq_no: i64,
    last_synced: Checkpoint,
    unsynced_seq_nos: Vec<i64>,
}

impl GenerationWriter {
    /// `TranslogWriter.create`: writes and fsyncs the header of a new
    /// generation file, then points `translog.ckp` at it, empty.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn create(
        disk: &dyn TranslogDisk,
        translog_uuid: &str,
        generation: i64,
        primary_term: i64,
        initial_min_translog_generation: i64,
        initial_global_checkpoint: i64,
        buffer_size: usize,
    ) -> Result<Self, TranslogError> {
        let name = generation_file_name(generation);
        let file = disk.open(&name, OpenMode::CreateNew)?;
        let header = TranslogHeader::new(translog_uuid, primary_term);
        let header_bytes = header.encode();
        file.write_at(0, &header_bytes)?;
        file.sync()?;
        // Java fsyncs the file but not the directory entry; a power loss
        // could then lose the file the checkpoint below names.
        disk.sync_dir()?;
        let checkpoint_file = disk.open(CHECKPOINT_FILE_NAME, OpenMode::Write)?;
        let offset = i64::try_from(header.size).unwrap_or(i64::MAX);
        let checkpoint = Checkpoint::empty(
            offset,
            generation,
            initial_global_checkpoint,
            initial_min_translog_generation,
        );
        checkpoint_file.write_at(0, &checkpoint.encode())?;
        checkpoint_file.sync()?;
        let written = u64::try_from(header.size).unwrap_or(u64::MAX);
        Ok(Self {
            name,
            generation,
            file,
            checkpoint_file,
            header,
            buffer: Vec::new(),
            buffer_size,
            written,
            total_offset: written,
            num_ops: 0,
            min_seq_no: NO_OPS_PERFORMED,
            max_seq_no: NO_OPS_PERFORMED,
            last_synced: checkpoint,
            unsynced_seq_nos: Vec::new(),
        })
    }

    pub(crate) fn generation(&self) -> i64 {
        self.generation
    }

    pub(crate) fn primary_term(&self) -> i64 {
        self.header.primary_term
    }

    pub(crate) fn total_operations(&self) -> i32 {
        self.num_ops
    }

    pub(crate) fn size_in_bytes(&self) -> u64 {
        self.total_offset
    }

    /// `TranslogWriter.add`: frames `op` straight into the buffer, first
    /// writing out a full buffer.
    pub(crate) fn add(&mut self, op: &Operation) -> Result<Location, TranslogError> {
        let seq_no = op.seq_no();
        let min = min_seq_no(self.min_seq_no, seq_no)
            .map_err(|e| TranslogError::Refused(e.to_owned()))?;
        let max = max_seq_no(self.max_seq_no, seq_no)
            .map_err(|e| TranslogError::Refused(e.to_owned()))?;
        let num_ops = self.num_ops.checked_add(1).ok_or_else(|| {
            TranslogError::Refused("a generation holds at most i32::MAX operations".to_owned())
        })?;
        if self.buffer.len() >= self.buffer_size {
            self.flush()?;
        }
        let start = self.buffer.len();
        // ALLOC: the buffer bound (written out once full), plus one operation.
        op.write_frame(&mut self.buffer)?;
        let size = u64::try_from(self.buffer.len().saturating_sub(start)).unwrap_or(u64::MAX);
        let offset = self.total_offset;
        self.total_offset = self.total_offset.saturating_add(size);
        self.min_seq_no = min;
        self.max_seq_no = max;
        self.num_ops = num_ops;
        if seq_no != UNASSIGNED_SEQ_NO {
            // ALLOC: one i64 an operation added since the last sync, as Java's
            // list of unsynced sequence numbers; a sync drains it.
            self.unsynced_seq_nos.push(seq_no);
        }
        Ok(Location {
            generation: self.generation,
            offset,
            size,
        })
    }

    /// Writes the buffer to the file, without fsync.
    pub(crate) fn flush(&mut self) -> Result<(), TranslogError> {
        if !self.buffer.is_empty() {
            self.file.write_at(self.written, &self.buffer)?;
            self.written = self.total_offset;
            self.buffer.clear();
        }
        Ok(())
    }

    /// `syncNeeded`.
    pub(crate) fn sync_needed(&self, global_checkpoint: i64, min_translog_generation: i64) -> bool {
        i64::try_from(self.total_offset).ok() != Some(self.last_synced.offset)
            || global_checkpoint != self.last_synced.global_checkpoint
            || min_translog_generation != self.last_synced.min_translog_generation
    }

    /// The first half of `TranslogWriter.syncUpTo`, while the translog is
    /// held: when anything changed, writes out the buffer and offers the
    /// checkpoint to `gate`, which the second half fsyncs without the
    /// translog. Returns the checkpoint's epoch, if any, and the sequence
    /// numbers durable once it is.
    pub(crate) fn prepare_sync(
        &mut self,
        global_checkpoint: i64,
        min_translog_generation: i64,
        gate: &SyncGate,
    ) -> Result<(Option<u64>, Vec<i64>), TranslogError> {
        if !self.sync_needed(global_checkpoint, min_translog_generation) {
            return Ok((None, Vec::new()));
        }
        let checkpoint = Checkpoint {
            offset: i64::try_from(self.total_offset).unwrap_or(i64::MAX),
            num_ops: self.num_ops,
            generation: self.generation,
            min_seq_no: self.min_seq_no,
            max_seq_no: self.max_seq_no,
            global_checkpoint,
            min_translog_generation,
            trimmed_above_seq_no: UNASSIGNED_SEQ_NO,
        };
        self.flush()?;
        let epoch = gate.offer(
            Arc::clone(&self.file),
            Arc::clone(&self.checkpoint_file),
            checkpoint,
        );
        // What the next sync compares against; the bytes are written, and
        // durable once `gate` ran this epoch or a later one.
        self.last_synced = checkpoint;
        Ok((Some(epoch), std::mem::take(&mut self.unsynced_seq_nos)))
    }

    /// The generation as written so far (after [`Self::flush`]), to read one
    /// operation at a known location: only its offset moves, so it is not a
    /// checkpoint any snapshot or reader trusts.
    pub(crate) fn written_view(&self) -> GenerationReader {
        GenerationReader {
            checkpoint: Checkpoint {
                offset: i64::try_from(self.written).unwrap_or(i64::MAX),
                ..self.last_synced
            },
            ..self.synced_view()
        }
    }

    /// The generation as of its last sync, to read.
    pub(crate) fn synced_view(&self) -> GenerationReader {
        GenerationReader {
            name: self.name.clone(),
            file: Arc::clone(&self.file),
            header: self.header.clone(),
            checkpoint: self.last_synced,
        }
    }
}
