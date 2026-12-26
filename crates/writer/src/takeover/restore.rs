//! Restoring a shard's published commit into a writer's directory.

use std::collections::BTreeMap;
use std::fmt;

use lucene_store::{DataOutput, Directory, FsIndexOutput};
use oss_blob::state::StateStore;
use oss_blob::{BlobError, BlobStore, ByteRange, ChunkSink};
use oss_format::{CommitManifest, FormatError, ShardRef};

/// What a register read first has room for: well over a thousand files.
const READ_FIRST: usize = 256 << 10;

/// The most a manifest read keeps: 16,384 files at well under 200 bytes.
const READ_MOST: usize = 4 << 20;

/// The commit a restore found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Restored {
    /// The commit's primary term.
    pub term: u64,
    /// The register's generation.
    pub generation: u64,
}

/// Why a commit was not restored; the directory is left for the caller to
/// drop.
#[derive(Debug)]
pub enum RestoreError {
    /// The store refused or failed a request.
    Blob(BlobError),
    /// The manifest does not parse or does not resolve.
    Format(FormatError),
    /// The directory refused a file.
    Directory(String),
    /// A blob ended before the file it holds (the named one) did.
    Short(String),
    /// A manifest too large to read.
    TooLarge,
    /// A file of unknown length (the named one), read by runs.
    Unsized(String),
}

impl fmt::Display for RestoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Blob(e) => write!(f, "reading the commit: {e}"),
            Self::Format(e) => write!(f, "the commit's manifest: {e}"),
            Self::Directory(e) => write!(f, "writing a restored file: {e}"),
            Self::Short(name) => write!(f, "the blob of [{name}] ends before the file does"),
            Self::TooLarge => f.write_str("a manifest too large to read"),
            Self::Unsized(name) => write!(f, "[{name}] has no length to read by runs"),
        }
    }
}

impl std::error::Error for RestoreError {}

impl From<BlobError> for RestoreError {
    fn from(e: BlobError) -> Self {
        Self::Blob(e)
    }
}

impl From<FormatError> for RestoreError {
    fn from(e: FormatError) -> Self {
        Self::Format(e)
    }
}

/// One file of a blob: where it starts and how long it is, if known.
struct Member {
    name: String,
    offset: u64,
    length: Option<u64>,
}

/// Copies into `dir` the files that the commit register of `shard` (in
/// `registers`) names, one ranged GET a blob through `buf`. `None` when the
/// register names no commit.
///
/// # Errors
///
/// A [`RestoreError`] when a request fails, the manifest cannot be read, the
/// directory refuses a file or a blob is shorter than its files.
pub fn restore(
    registers: &dyn StateStore,
    store: &dyn BlobStore,
    base: &str,
    shard: &ShardRef<'_>,
    dir: &dyn Directory,
    buf: &mut [u8],
) -> Result<Option<Restored>, RestoreError> {
    let key = shard.manifest_key(base)?;
    let Some((value, generation)) = read_manifest(registers, &key)? else {
        return Ok(None);
    };
    restore_value(store, base, shard, &value, generation, dir, buf).map(Some)
}

/// Copies the files of the commit `value` (a commit manifest, read from the
/// shard's register or from its bucket entry) into `dir`, as [`restore`]
/// does; `generation` is the version it was read at.
///
/// # Errors
///
/// As [`restore`].
pub fn restore_value(
    store: &dyn BlobStore,
    base: &str,
    shard: &ShardRef<'_>,
    value: &[u8],
    generation: u64,
    dir: &dyn Directory,
    buf: &mut [u8],
) -> Result<Restored, RestoreError> {
    restore_value_as(
        store,
        base,
        shard,
        (value, generation),
        dir,
        buf,
        Reads::Spans,
    )
}

/// How a restore reads the files of one blob.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reads {
    /// One ranged GET over the span the files cover, gaps included: the
    /// fewest requests from an object store.
    Spans,
    /// One read for each run of files that touch, never a byte between
    /// them: for a store that holds only the files' extents (a node's
    /// local copies), which has no gap bytes to serve. Every file's length
    /// must be known: a file of unknown length is refused before any read,
    /// since such a store cannot serve a whole blob.
    Runs,
}

/// [`restore_value`] reading each blob as `reads` says, from the commit
/// `value` read at version `generation`.
///
/// # Errors
///
/// As [`restore`].
pub fn restore_value_as(
    store: &dyn BlobStore,
    base: &str,
    shard: &ShardRef<'_>,
    (value, generation): (&[u8], u64),
    dir: &dyn Directory,
    buf: &mut [u8],
    reads: Reads,
) -> Result<Restored, RestoreError> {
    let manifest = CommitManifest::parse(value)?;
    for (blob, members) in blobs_of(base, shard, &manifest)? {
        spread_as(store, &blob, &members, dir, buf, reads)?;
    }
    Ok(Restored {
        term: manifest.term,
        generation,
    })
}

/// The files of `manifest`, by the blob they are in, each blob's in offset
/// order.
fn blobs_of(
    base: &str,
    shard: &ShardRef<'_>,
    manifest: &CommitManifest,
) -> Result<BTreeMap<String, Vec<Member>>, RestoreError> {
    // ALLOC: one entry a blob of the commit, one member a file.
    let mut blobs: BTreeMap<String, Vec<Member>> = BTreeMap::new();
    for extent in shard.resolve(base, manifest)? {
        blobs.entry(extent.key).or_default().push(Member {
            name: extent.name.into_owned(),
            offset: extent.offset,
            length: extent.length,
        });
    }
    for members in blobs.values_mut() {
        members.sort_by_key(|m| m.offset);
    }
    Ok(blobs)
}

/// The largest file a restore allocates whole before reading it: past any
/// segment file Lucene's merge policy writes (5 GiB merged segments).
const SIZED_MOST: u64 = 16 << 30;

/// One file to restore: its name and where it is, a blob key, the offset
/// in it and its length.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileAt {
    /// The file's name in the directory.
    pub name: String,
    /// The blob it is in.
    pub key: String,
    /// Where in the blob it starts.
    pub offset: u64,
    /// Its length.
    pub length: u64,
}

/// Copies the files `files` into `dir`, one ranged GET a blob, as
/// [`restore_value`] copies a whole commit.
///
/// # Errors
///
/// As [`restore`].
pub fn restore_files(
    store: &dyn BlobStore,
    files: &[FileAt],
    dir: &dyn Directory,
    buf: &mut [u8],
) -> Result<(), RestoreError> {
    restore_files_as(store, files, dir, buf, Reads::Spans)
}

/// [`restore_files`] reading each blob as `reads` says.
///
/// # Errors
///
/// As [`restore`].
pub fn restore_files_as(
    store: &dyn BlobStore,
    files: &[FileAt],
    dir: &dyn Directory,
    buf: &mut [u8],
    reads: Reads,
) -> Result<(), RestoreError> {
    // ALLOC: one entry a blob named, one member a file.
    let mut blobs: BTreeMap<&str, Vec<Member>> = BTreeMap::new();
    for file in files {
        blobs.entry(file.key.as_str()).or_default().push(Member {
            name: file.name.clone(),
            offset: file.offset,
            length: Some(file.length),
        });
    }
    for (blob, mut members) in blobs {
        members.sort_by_key(|m| m.offset);
        spread_as(store, blob, &members, dir, buf, reads)?;
    }
    Ok(())
}

/// The register's value and generation; `None` when there is none.
pub(super) fn read_manifest(
    registers: &dyn StateStore,
    key: &str,
) -> Result<Option<(Vec<u8>, u64)>, RestoreError> {
    for size in [READ_FIRST, READ_MOST] {
        // ALLOC: one buffer a restore's register read, at most manifest-sized.
        let mut buf = vec![0u8; size];
        match registers.read(key, &mut buf) {
            Ok(Some(read)) => {
                buf.truncate(read.len);
                return Ok(Some((buf, read.generation)));
            }
            Ok(None) => return Ok(None),
            // A larger manifest than this buffer: once more with room for the most.
            Err(BlobError::InvalidArgument(_)) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Err(RestoreError::TooLarge)
}

/// Streams the files `members` (sorted by offset) of `blob` into one new
/// file each: in one read of their span, or one read a run of files that
/// touch.
fn spread_as(
    store: &dyn BlobStore,
    blob: &str,
    members: &[Member],
    dir: &dyn Directory,
    buf: &mut [u8],
    reads: Reads,
) -> Result<(), RestoreError> {
    if reads == Reads::Spans {
        return spread(store, blob, members, dir, buf);
    }
    if let Some(open) = members.iter().find(|m| m.length.is_none()) {
        // ALLOC: error path; one name.
        return Err(RestoreError::Unsized(open.name.clone()));
    }
    let mut rest = members;
    while !rest.is_empty() {
        let n = run_len(rest);
        let (run, tail) = rest.split_at(n);
        spread(store, blob, run, dir, buf)?;
        rest = tail;
    }
    Ok(())
}

/// How many of `members`, from the first, make one run: each starts at or
/// before where the run so far ends. A file of unknown length runs to the
/// blob's end, so whatever follows it joins its run.
fn run_len(members: &[Member]) -> usize {
    let mut end = members.first().map_or(0, |m| m.offset);
    for (i, m) in members.iter().enumerate() {
        if i > 0 && m.offset > end {
            return i;
        }
        end = match m.length {
            Some(len) => end.max(m.offset.saturating_add(len)),
            None => u64::MAX,
        };
    }
    members.len()
}

/// Streams the span of `blob` that `members` cover into one new file each.
fn spread(
    store: &dyn BlobStore,
    blob: &str,
    members: &[Member],
    dir: &dyn Directory,
    buf: &mut [u8],
) -> Result<(), RestoreError> {
    let first = members.first().map_or(0, |m| m.offset);
    // A blob of one file of unknown length has no end: the stream is the file.
    let end = members.iter().try_fold(first, |end, m| {
        m.length.map(|l| end.max(m.offset.saturating_add(l)))
    });
    let range = match end {
        Some(end) if end > first => ByteRange::From {
            start: first,
            len: end.saturating_sub(first),
        },
        Some(_) => return empty(members, dir),
        None => ByteRange::Full,
    };
    let mut sink = Spread {
        dir,
        members,
        // A whole-blob GET streams from the blob's first byte, whatever
        // offset the first file starts at.
        at: if range == ByteRange::Full { 0 } else { first },
        next: 0,
        out: None,
        failed: None,
    };
    let outcome = store.get(blob, range, buf, &mut sink);
    if let Some(e) = sink.failed.take() {
        return Err(RestoreError::Directory(e));
    }
    match outcome {
        Ok(_) => sink.finish(),
        // A blob shorter than where its files start.
        Err(BlobError::InvalidRange) => Err(RestoreError::Short(
            // ALLOC: error path; one name.
            members.first().map(|m| m.name.clone()).unwrap_or_default(),
        )),
        Err(e) => Err(e.into()),
    }
}

/// Files of no bytes: created, with nothing to read.
fn empty(members: &[Member], dir: &dyn Directory) -> Result<(), RestoreError> {
    for m in members {
        dir.create_output(&m.name)
            .and_then(FsIndexOutput::close)
            // ALLOC: error path; one message.
            .map_err(|e| RestoreError::Directory(e.to_string()))?;
    }
    Ok(())
}

/// A GET's sink that cuts the stream into the members it holds.
struct Spread<'a> {
    dir: &'a dyn Directory,
    members: &'a [Member],
    /// The blob offset of the next byte.
    at: u64,
    /// The member being written, or the next to start.
    next: usize,
    out: Option<FsIndexOutput>,
    failed: Option<String>,
}

impl Spread<'_> {
    /// Ends the last member, and checks the stream held every file.
    fn finish(mut self) -> Result<(), RestoreError> {
        let Some(m) = self.members.get(self.next) else {
            return Ok(());
        };
        // A whole blob of unknown length ends with the stream.
        if m.length.is_none() && self.next.saturating_add(1) == self.members.len() {
            if let Some(out) = self.out.take() {
                out.close()
                    // ALLOC: error path; one message.
                    .map_err(|e| RestoreError::Directory(e.to_string()))?;
            } else {
                empty(self.members.get(self.next..).unwrap_or_default(), self.dir)?;
            }
            return Ok(());
        }
        // ALLOC: error path; one name.
        Err(RestoreError::Short(m.name.clone()))
    }
}

impl ChunkSink for Spread<'_> {
    fn accept(&mut self, chunk: &[u8]) -> oss_blob::BlobResult<()> {
        let mut rest = chunk;
        while !rest.is_empty() {
            let Some(m) = self.members.get(self.next) else {
                // Bytes past the last file are not part of the commit.
                return Ok(());
            };
            if self.out.is_none() && self.at < m.offset {
                let skip = usize::try_from(m.offset.saturating_sub(self.at))
                    .unwrap_or(usize::MAX)
                    .min(rest.len());
                rest = rest.get(skip..).unwrap_or_default();
                self.at = self.at.saturating_add(u64::try_from(skip).unwrap_or(0));
                continue;
            }
            if self.out.is_none() {
                // A file of known length is created at that length: a memory
                // directory then holds it once, never a grown buffer and a copy.
                // Its whole length is allocated before a byte arrives, so a
                // length past `SIZED_MOST` (no real segment file's) grows as
                // its bytes arrive instead.
                let created = match m.length {
                    // ALLOC: the file's length, at most SIZED_MOST, inside the
                    // commit bytes the open reserved.
                    Some(len) if len <= SIZED_MOST => self.dir.create_output_sized(&m.name, len),
                    _ => self.dir.create_output(&m.name),
                };
                match created {
                    Ok(out) => self.out = Some(out),
                    Err(e) => {
                        // ALLOC: error path; one message.
                        self.failed = Some(e.to_string());
                        return Err(BlobError::Stream("the directory refused a file"));
                    }
                }
            }
            let end = m.length.map(|l| m.offset.saturating_add(l));
            let room = end.map_or(usize::MAX, |end| {
                usize::try_from(end.saturating_sub(self.at)).unwrap_or(usize::MAX)
            });
            let take = room.min(rest.len());
            let (head, tail) = rest.split_at(take);
            if let Some(out) = self.out.as_mut() {
                out.write_bytes(head);
            }
            self.at = self.at.saturating_add(u64::try_from(take).unwrap_or(0));
            rest = tail;
            if end.is_some_and(|end| self.at >= end) {
                if let Some(out) = self.out.take()
                    && let Err(e) = out.close()
                {
                    // ALLOC: error path; one message.
                    self.failed = Some(e.to_string());
                    return Err(BlobError::Stream("the directory refused a file"));
                }
                self.next = self.next.saturating_add(1);
            }
        }
        Ok(())
    }
}

mod pieces;

pub use pieces::{PART, restore_fanned, restore_files_fanned, restore_value_fanned};

#[cfg(test)]
mod tests;
