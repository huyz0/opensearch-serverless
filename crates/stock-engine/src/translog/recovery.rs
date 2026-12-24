//! Opening a translog's files: `translog.ckp`, the checkpoints of closed
//! generations, and `recoverFromFiles`, which checks every generation from
//! the checkpoint's minimum up before the translog takes a write.

use super::checkpoint::Checkpoint;
use super::disk::{OpenMode, TranslogDisk};
use super::error::TranslogError;
use super::header::TranslogHeader;
use super::reader::GenerationReader;
use super::{CHECKPOINT_FILE_NAME, checkpoint_file_name, generation_file_name};

/// The copy of `translog.ckp` a roll renames into place.
const CHECKPOINT_COPY: &str = "translog.ckp.copy";

/// `Translog.readCheckpoint`: `translog.ckp`.
pub(crate) fn read_checkpoint(disk: &dyn TranslogDisk) -> Result<Checkpoint, TranslogError> {
    read_checkpoint_file(disk, CHECKPOINT_FILE_NAME)
}

fn read_checkpoint_file(disk: &dyn TranslogDisk, name: &str) -> Result<Checkpoint, TranslogError> {
    read_checkpoint_bytes(disk, name).map(|(checkpoint, _)| checkpoint)
}

/// A checkpoint file, checked, and its bytes as found.
fn read_checkpoint_bytes(
    disk: &dyn TranslogDisk,
    name: &str,
) -> Result<(Checkpoint, Vec<u8>), TranslogError> {
    let file = disk.open(name, OpenMode::Read).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            TranslogError::corrupted(name, "checkpoint file doesn't exist")
        } else {
            TranslogError::Io(e)
        }
    })?;
    let len = usize::try_from(file.len()?).unwrap_or(usize::MAX);
    if len > super::checkpoint::CHECKPOINT_FILE_SIZE {
        return Err(TranslogError::corrupted(
            name,
            format!("checkpoint is {len} bytes"),
        ));
    }
    // ALLOC: at most the 88-byte checkpoint, checked above.
    let mut bytes = vec![0u8; len];
    super::header::read_or_truncated(name, file.as_ref(), 0, &mut bytes)?;
    let checkpoint = Checkpoint::decode(name, &bytes)?;
    Ok((checkpoint, bytes))
}

/// `Translog.readGlobalCheckpoint`: the global checkpoint in `translog.ckp`,
/// after checking its generation belongs to `translog_uuid`.
///
/// # Errors
///
/// [`TranslogError::Corrupted`] for a damaged checkpoint or header, or
/// another translog's UUID.
pub fn read_global_checkpoint(
    disk: &dyn TranslogDisk,
    translog_uuid: &str,
) -> Result<i64, TranslogError> {
    read_checked_checkpoint(disk, translog_uuid).map(|c| c.global_checkpoint)
}

/// `Translog.readMinTranslogGeneration`, as [`read_global_checkpoint`].
///
/// # Errors
///
/// As [`read_global_checkpoint`].
pub fn read_min_translog_generation(
    disk: &dyn TranslogDisk,
    translog_uuid: &str,
) -> Result<i64, TranslogError> {
    read_checked_checkpoint(disk, translog_uuid).map(|c| c.min_translog_generation)
}

fn read_checked_checkpoint(
    disk: &dyn TranslogDisk,
    translog_uuid: &str,
) -> Result<Checkpoint, TranslogError> {
    let checkpoint = read_checkpoint(disk)?;
    let name = generation_file_name(checkpoint.generation);
    let file = disk.open(&name, OpenMode::Read)?;
    TranslogHeader::read(&name, file.as_ref(), Some(translog_uuid))?;
    Ok(checkpoint)
}

/// `recoverFromFiles`: every generation from the checkpoint's minimum to
/// its own, newest checked first, returned oldest first.
pub(crate) fn recover_from_files(
    disk: &dyn TranslogDisk,
    checkpoint: Checkpoint,
    translog_uuid: &str,
) -> Result<Vec<GenerationReader>, TranslogError> {
    let min = checkpoint.min_translog_generation;
    let mut readers = Vec::new();
    let mut generation = checkpoint.generation;
    while generation >= min {
        let name = generation_file_name(generation);
        if !disk.exists(&name)? {
            return Err(TranslogError::corrupted(
                &name,
                format!(
                    "translog file doesn't exist with generation: {generation} recovering from: {min} checkpoint: {} - translog ids must be consecutive",
                    checkpoint.generation
                ),
            ));
        }
        let reader_checkpoint = if generation == checkpoint.generation {
            checkpoint
        } else {
            read_checkpoint_file(disk, &checkpoint_file_name(generation))?
        };
        // ALLOC: one reader a generation the checkpoint names.
        readers.push(GenerationReader::open(
            disk,
            reader_checkpoint,
            translog_uuid,
        )?);
        generation = generation.saturating_sub(1);
    }
    readers.reverse();
    // A crash between moving the minimum and deleting leaves one behind.
    let stale = min.saturating_sub(1);
    let _ = disk.remove(&generation_file_name(stale));
    let _ = disk.remove(&checkpoint_file_name(stale));
    let commit = checkpoint_file_name(checkpoint.generation);
    if disk.exists(&commit)? {
        let on_disk = read_checkpoint_file(disk, &commit)?;
        // Java's Checkpoint.equals leaves the minimum generation out.
        let same = Checkpoint {
            min_translog_generation: checkpoint.min_translog_generation,
            ..on_disk
        } == checkpoint;
        if !same {
            return Err(TranslogError::corrupted(
                &commit,
                format!(
                    "checkpoint file {commit} already exists but has corrupted content: expected {checkpoint:?} but got {on_disk:?}"
                ),
            ));
        }
    } else {
        copy_checkpoint_to(disk, &commit)?;
    }
    Ok(readers)
}

/// `copyCheckpointTo`: `translog.ckp` copied to a temporary file, fsynced,
/// renamed over `target`, then the directory fsynced.
pub(crate) fn copy_checkpoint_to(
    disk: &dyn TranslogDisk,
    target: &str,
) -> Result<(), TranslogError> {
    // The bytes as found, as Java's Files.copy: a version-3 checkpoint stays one.
    let (_, bytes) = read_checkpoint_bytes(disk, CHECKPOINT_FILE_NAME)?;
    let copy = disk.open(CHECKPOINT_COPY, OpenMode::Truncate)?;
    copy.write_at(0, &bytes)?;
    copy.sync()?;
    disk.rename(CHECKPOINT_COPY, target)?;
    disk.sync_dir()?;
    Ok(())
}
