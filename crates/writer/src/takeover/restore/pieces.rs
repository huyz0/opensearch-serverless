//! A restore that reads a commit's large files in ranged parts, several at
//! once: each file over [`PART`] is held whole, one GET a part, and handed
//! to its directory with `write_file`, while the rest of each blob is read as one span, as
//! [`super::restore_value_as`] reads it. The node's [`ReadFanout`] bounds
//! the reads in flight.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use lucene_store::Directory;

use super::whole::WholeFile;
use oss_blob::{BlobError, BlobStore, ByteRange};
use oss_format::{CommitManifest, ShardRef};

use oss_blob::state::StateStore;

use super::{
    FileAt, Member, Reads, RestoreError, Restored, blobs_of, read_manifest, restore_files_as,
    restore_value_as, spread,
};
use crate::takeover::fanout::ReadFanout;

/// The size of one ranged read of a large file; a file this size or smaller
/// is read with the rest of its blob.
pub const PART: u64 = 16 << 20;

/// [`super::restore_value`] with reads fanned out as `fanout` allows. At a
/// fan-out of 1, exactly [`super::restore_value`]: one span a blob, in order.
///
/// # Errors
///
/// As [`super::restore`].
pub fn restore_value_fanned(
    store: &dyn BlobStore,
    base: &str,
    shard: &ShardRef<'_>,
    (value, generation): (&[u8], u64),
    dir: &dyn Directory,
    buf: &mut [u8],
    fanout: &ReadFanout,
) -> Result<Restored, RestoreError> {
    if fanout.fanout() <= 1 {
        return restore_value_as(
            store,
            base,
            shard,
            (value, generation),
            dir,
            buf,
            Reads::Spans,
        );
    }
    let manifest = CommitManifest::parse(value)?;
    fanned(store, blobs_of(base, shard, &manifest)?, dir, buf, fanout)?;
    Ok(Restored {
        term: manifest.term,
        generation,
    })
}

/// [`super::restore_files`] with reads fanned out as `fanout` allows. At a
/// fan-out of 1, exactly [`super::restore_files`]: one span a blob.
///
/// # Errors
///
/// As [`super::restore`].
pub fn restore_files_fanned(
    store: &dyn BlobStore,
    files: &[FileAt],
    dir: &dyn Directory,
    buf: &mut [u8],
    fanout: &ReadFanout,
) -> Result<(), RestoreError> {
    if fanout.fanout() <= 1 {
        return restore_files_as(store, files, dir, buf, Reads::Spans);
    }
    // ALLOC: one entry a blob named, one member a file.
    let mut blobs: std::collections::BTreeMap<String, Vec<Member>> =
        std::collections::BTreeMap::new();
    for file in files {
        // ALLOC: one key a blob, one name a file.
        blobs.entry(file.key.clone()).or_default().push(Member {
            name: file.name.clone(),
            offset: file.offset,
            length: Some(file.length),
        });
    }
    for members in blobs.values_mut() {
        members.sort_by_key(|m| m.offset);
    }
    fanned(store, blobs, dir, buf, fanout)
}

/// [`super::restore`] with reads fanned out as `fanout` allows.
///
/// # Errors
///
/// As [`super::restore`].
pub fn restore_fanned(
    registers: &dyn StateStore,
    store: &dyn BlobStore,
    base: &str,
    shard: &ShardRef<'_>,
    dir: &dyn Directory,
    buf: &mut [u8],
    fanout: &ReadFanout,
) -> Result<Option<Restored>, RestoreError> {
    let key = shard.manifest_key(base)?;
    let Some((value, generation)) = read_manifest(registers, &key)? else {
        return Ok(None);
    };
    restore_value_fanned(store, base, shard, (&value, generation), dir, buf, fanout).map(Some)
}

/// Restores the files of `blobs` (each blob's in offset order) into `dir`:
/// large files in parts, the rest of each blob in its span.
fn fanned(
    store: &dyn BlobStore,
    blobs: std::collections::BTreeMap<String, Vec<Member>>,
    dir: &dyn Directory,
    buf: &mut [u8],
    fanout: &ReadFanout,
) -> Result<(), RestoreError> {
    // ALLOC: one entry a large file of the commit, one a blob of the rest.
    let mut parted: Vec<(WholeFile, String, u64)> = Vec::new();
    let mut spans: Vec<(String, Vec<Member>)> = Vec::new();
    for (blob, members) in blobs {
        // The files between two parted ones are one span: a span never
        // covers a parted file's bytes, so none is read twice.
        // ALLOC: one entry a file of the blob read in a span.
        let mut rest = Vec::with_capacity(members.len());
        for m in members {
            let sized = match m.length {
                Some(len) if len > PART => WholeFile::create(dir, &m.name, len)
                    // ALLOC: error path; one message.
                    .map_err(|e| RestoreError::Directory(e.to_string()))?,
                // A directory that does not keep files in memory reads it in
                // the span.
                _ => None,
            };
            match sized {
                Some(file) => {
                    parted.push((file, blob.clone(), m.offset));
                    if !rest.is_empty() {
                        spans.push((blob.clone(), std::mem::take(&mut rest)));
                    }
                }
                None => rest.push(m),
            }
        }
        if !rest.is_empty() {
            spans.push((blob, rest));
        }
    }
    let tasks = plan(&mut parted, &spans)?;
    run(store, &tasks, dir, buf, fanout)?;
    drop(tasks);
    for (file, _, _) in parted {
        file.publish(dir)
            // ALLOC: error path; one message.
            .map_err(|e| RestoreError::Directory(e.to_string()))?;
    }
    Ok(())
}

/// One read of a restore.
enum Task<'a> {
    /// `len` bytes of `blob` from `start`, into `piece` of file `name`.
    Part {
        blob: &'a str,
        start: u64,
        name: &'a str,
        piece: Mutex<Option<&'a mut [u8]>>,
    },
    /// The span of `blob` its `members` cover, into new files.
    Span {
        blob: &'a str,
        members: &'a [Member],
    },
}

/// The parts of every large file, then the spans: the long reads start
/// first.
fn plan<'a>(
    parted: &'a mut [(WholeFile, String, u64)],
    spans: &'a [(String, Vec<Member>)],
) -> Result<Vec<Task<'a>>, RestoreError> {
    // ALLOC: one task a part and one a span, bounded by the commit's files
    // and bytes.
    let mut tasks = Vec::new();
    for (file, blob, offset) in parted.iter_mut() {
        let (name, bytes) = file
            .name_and_bytes_mut()
            // ALLOC: error path; one message.
            .ok_or_else(|| {
                RestoreError::Directory("a restored file shared before it is full".to_owned())
            })?;
        let mut start = *offset;
        for piece in bytes.chunks_mut(usize::try_from(PART).unwrap_or(usize::MAX)) {
            let len = u64::try_from(piece.len()).unwrap_or(u64::MAX);
            tasks.push(Task::Part {
                blob,
                start,
                name,
                piece: Mutex::new(Some(piece)),
            });
            start = start.saturating_add(len);
        }
    }
    for (blob, members) in spans {
        tasks.push(Task::Span { blob, members });
    }
    Ok(tasks)
}

/// Runs `tasks` on this thread and on as many helpers as `fanout` has free,
/// each taking the next task until none is left or one failed.
fn run(
    store: &dyn BlobStore,
    tasks: &[Task<'_>],
    dir: &dyn Directory,
    buf: &mut [u8],
    fanout: &ReadFanout,
) -> Result<(), RestoreError> {
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let failed: Mutex<Option<RestoreError>> = Mutex::new(None);
    let work = |buf: &mut [u8]| {
        while !stop.load(Ordering::Acquire) {
            let Some(task) = tasks.get(next.fetch_add(1, Ordering::AcqRel)) else {
                return;
            };
            if let Err(e) = task.read(store, dir, buf) {
                stop.store(true, Ordering::Release);
                let mut first = failed
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                first.get_or_insert(e);
                return;
            }
        }
    };
    let buf_len = buf.len();
    std::thread::scope(|scope| {
        for _ in 1..tasks.len() {
            let Some(helper) = fanout.helper() else {
                break;
            };
            let work = &work;
            let spawned = std::thread::Builder::new()
                // ALLOC: one thread name a helper, a few bytes.
                .name("oss-restore-read".to_owned())
                .spawn_scoped(scope, move || {
                    let _helper = helper;
                    // ALLOC: one read buffer a helper, the restore's own
                    // buffer's size; at most fan-out less one node-wide.
                    let mut own = vec![0u8; buf_len];
                    work(&mut own);
                });
            // A thread the system refuses is a helper not had: the helper
            // went back as the closure dropped, and this thread reads on.
            if spawned.is_err() {
                break;
            }
        }
        work(buf);
    });
    match failed
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
    {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

impl Task<'_> {
    fn read(
        &self,
        store: &dyn BlobStore,
        dir: &dyn Directory,
        buf: &mut [u8],
    ) -> Result<(), RestoreError> {
        match self {
            Task::Span { blob, members } => spread(store, blob, members, dir, buf),
            Task::Part {
                blob,
                start,
                name,
                piece,
            } => {
                let taken = piece
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                let Some(piece) = taken else {
                    return Ok(());
                };
                read_part(store, blob, *start, name, piece, buf)
            }
        }
    }
}

/// Reads `piece.len()` bytes of `blob` from `start` into `piece`.
fn read_part(
    store: &dyn BlobStore,
    blob: &str,
    start: u64,
    name: &str,
    piece: &mut [u8],
    buf: &mut [u8],
) -> Result<(), RestoreError> {
    let len = u64::try_from(piece.len()).unwrap_or(u64::MAX);
    let mut at = 0usize;
    let mut sink = |chunk: &[u8]| {
        let end = at.saturating_add(chunk.len());
        let Some(dst) = piece.get_mut(at..end) else {
            return Err(BlobError::Stream("a ranged read past its part"));
        };
        dst.copy_from_slice(chunk);
        at = end;
        Ok(())
    };
    match store.get(blob, ByteRange::From { start, len }, buf, &mut sink) {
        Ok(_) if at == piece.len() => Ok(()),
        // A blob that ends before the file does.
        // ALLOC: error path; one name.
        Ok(_) | Err(BlobError::InvalidRange) => Err(RestoreError::Short(name.to_owned())),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
#[path = "pieces_tests.rs"]
mod tests;
