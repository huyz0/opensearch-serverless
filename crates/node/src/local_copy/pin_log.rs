//! A held shard's pins on this node's disk (docs/specs/ebs-copy-confirm):
//! one log a held shard of the changes its pins took, fsynced before the
//! confirmation counts on them, and replayed at start before any eviction.
//!
//! A log is frames: the payload's length and CRC-32 (each a little-endian
//! `u32`), then the payload. The first frame names the shard, its index
//! when known and its mode, after a magic and the format's version; a log
//! of a later version stops the start rather than being removed. The logs
//! live in their own directory, [`SUBDIR`], which an older build never
//! reads (docs/specs/ebs-accept, EA-vi design P). The rest are
//! a request applied ([`Op::Apply`]), a release alone ([`Op::Release`], a
//! request refused after its generation let sets go) or a set restored
//! ([`Op::Restore`], what a rewrite writes). Replay stops at the first
//! frame that is short or does not check (a crash cut the append short:
//! nothing counted on it) and cuts the file there. A log grown past twice
//! its last rewrite, and past [`COMPACT_MIN`], is rewritten as a snapshot.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, BufWriter, ErrorKind, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use oss_cluster::pins::{CommitKey, Files, ShardPins};
use sha2::{Digest, Sha256};

use super::named::Run;

mod codec;

use codec::{Parsed, VERSION, frame, op_payload, parse, read_frame, shard_payload};

/// The subdirectory of the configured directory the logs live in.
pub(super) const SUBDIR: &str = "pins.v2";

/// The subdirectory older builds keep their logs in.
pub(super) const OLD_SUBDIR: &str = "pins";

/// A log's file name ends with it; a rewrite's staged file adds [`STAGED`].
const SUFFIX: &str = ".pins";

/// Ends a rewrite's file until it replaces the log.
const STAGED: &str = ".tmp";

/// The runs one restore frame carries at most, within the frame bound.
const RESTORE_RUNS: usize = 256;

/// The size under which a log is never rewritten.
pub(super) const COMPACT_MIN: u64 = 64 << 10;

/// One change a log records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Op<R> {
    /// A request applied: replayed through [`ShardPins::apply`].
    Apply(CommitKey, Files, Vec<R>),
    /// The sets a request over this generation let go, the request refused.
    Release(u64),
    /// Runs added to a set as they are, from a rewrite.
    Restore(CommitKey, Vec<R>),
}

/// Where a held shard's log stands: its valid length, its length after its
/// last rewrite, and whether it must be rewritten before the next change
/// (an fsync failed, so what it holds is not known to be on disk).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct LogState {
    pub len: u64,
    pub rewritten: u64,
    pub stale: bool,
}

/// An append written and not yet fsynced: synced through
/// [`PinFiles::sync`] after the locks are let go. The log's name is synced
/// when the append creates it, under the locks.
pub(super) struct Pending {
    file: File,
}

/// One held shard a replay found: its name, its index name when the log
/// knows it, whether its index keeps its files on node disks, its pins
/// and its log.
pub(super) type Replay = (String, Option<String>, bool, ShardPins<Run>, LogState);

/// What a replay found.
#[derive(Debug, Default)]
pub(super) struct Replayed {
    /// Each held shard with pins: its name, its index name when the log
    /// knows it, its mode, its pins and its log.
    pub shards: Vec<Replay>,
    /// Logs cut at a frame that did not check.
    pub torn: u64,
    /// Files removed: staged rewrites, logs that name no shard of theirs,
    /// and logs that replay to nothing.
    pub discarded: u64,
}

/// The pin logs of one node, in one directory.
pub(super) struct PinFiles {
    dir: PathBuf,
    /// Set when an fsync failed: pages another append's fsync reported
    /// clean may not be on disk, so nothing is recorded until a restart
    /// replays what is.
    broken: AtomicBool,
    /// Appends fsynced.
    syncs: AtomicU64,
    /// Fails the next fsync, as a disk error would.
    #[cfg(test)]
    pub fail_next_sync: AtomicBool,
}

impl PinFiles {
    /// The logs in `dir`, created if missing.
    ///
    /// # Errors
    ///
    /// The directory cannot be created.
    pub(super) fn new(dir: PathBuf) -> io::Result<Self> {
        std::fs::create_dir_all(&dir)?;
        if let Some(parent) = dir.parent() {
            sync_dir(parent)?;
        }
        Ok(Self {
            dir,
            broken: AtomicBool::new(false),
            syncs: AtomicU64::new(0),
            #[cfg(test)]
            fail_next_sync: AtomicBool::new(false),
        })
    }

    /// Appends fsynced so far.
    pub(super) fn syncs(&self) -> u64 {
        self.syncs.load(Ordering::Relaxed)
    }

    /// Makes `pending` durable.
    ///
    /// # Errors
    ///
    /// The fsync failed: nothing more is recorded until a restart.
    pub(super) fn sync(&self, pending: Pending) -> io::Result<()> {
        #[cfg(test)]
        if self.fail_next_sync.swap(false, Ordering::Relaxed) {
            self.broken.store(true, Ordering::Relaxed);
            return Err(io::Error::other("a planted fsync failure"));
        }
        pending
            .file
            .sync_data()
            .inspect_err(|_| self.broken.store(true, Ordering::Relaxed))?;
        self.syncs.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// The log of `shard`: a digest of its name, so any name fits.
    fn path(&self, shard: &str) -> PathBuf {
        let digest = Sha256::digest(shard.as_bytes());
        // ALLOC: one file name, 64 hex digits and the suffix.
        let mut name = String::with_capacity(70);
        for b in digest {
            name.push(char::from(HEX[usize::from(b >> 4)]));
            name.push(char::from(HEX[usize::from(b & 15)]));
        }
        name.push_str(SUFFIX);
        self.dir.join(name)
    }

    /// Records `op` in `shard`'s log, whose pins become `next`. Appends,
    /// returning the append to fsync, unless the log is stale or has grown
    /// past twice its last rewrite: then rewrites it as `next`, synced.
    ///
    /// # Errors
    ///
    /// The log could not be written, an fsync failed before, or a frame
    /// would pass its bounds: `state` is unchanged, and the next change cuts
    /// what this one left.
    pub(super) fn record(
        &self,
        (shard, index, on_disks): (&str, Option<&str>, bool),
        state: &mut LogState,
        op: &Op<Run>,
        next: &ShardPins<Run>,
    ) -> io::Result<Option<Pending>> {
        if self.broken.load(Ordering::Relaxed) {
            return Err(io::Error::other("a pin log fsync failed: restart"));
        }
        if state.stale || self.cut(shard, state) {
            self.rewrite((shard, index, on_disks), state, next)?;
            return Ok(None);
        }
        let pending = self.append((shard, index, on_disks), state, op)?;
        if state.len > COMPACT_MIN.max(state.rewritten.saturating_mul(2))
            && self.rewrite((shard, index, on_disks), state, next).is_ok()
        {
            return Ok(None);
        }
        Ok(Some(pending))
    }

    /// Whether `shard`'s log is no longer what this process wrote: gone or
    /// shorter, so an append would follow bytes it never wrote.
    fn cut(&self, shard: &str, state: &LogState) -> bool {
        state.len > 0
            && std::fs::metadata(self.path(shard))
                .map_or(true, |m| !m.is_file() || m.len() < state.len)
    }

    fn append(
        &self,
        (shard, index, on_disks): (&str, Option<&str>, bool),
        state: &mut LogState,
        op: &Op<Run>,
    ) -> io::Result<Pending> {
        // ALLOC: one request's frames, bounded by its 256 files.
        let mut bytes = Vec::new();
        if state.len == 0 {
            frame(&mut bytes, |p| shard_payload(p, shard, index, on_disks))?;
        }
        frame(&mut bytes, |p| op_payload(p, op))?;
        let path = self.path(shard);
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        // What a failed append left past the valid length goes.
        if file.metadata()?.len() != state.len {
            file.set_len(state.len)?;
        }
        file.seek(SeekFrom::Start(state.len))?;
        file.write_all(&bytes)?;
        if state.len == 0 {
            // The name is durable before any append to it counts, whoever
            // syncs that append.
            sync_dir(&self.dir)?;
        }
        state.len = state.len.saturating_add(bytes.len() as u64);
        Ok(Pending { file })
    }

    /// Writes `pins` as `shard`'s whole log, synced, in place of the old.
    ///
    /// # Errors
    ///
    /// The staged file could not be written or put in place.
    pub(super) fn rewrite(
        &self,
        (shard, index, on_disks): (&str, Option<&str>, bool),
        state: &mut LogState,
        pins: &ShardPins<Run>,
    ) -> io::Result<()> {
        let path = self.path(shard);
        let mut staged = path.clone().into_os_string();
        staged.push(STAGED);
        let staged = PathBuf::from(staged);
        let mut out = BufWriter::new(File::create(&staged)?);
        // ALLOC: one frame at a time, at most `RESTORE_RUNS` runs.
        let mut bytes = Vec::new();
        // ALLOC: one restore frame's runs, at most `RESTORE_RUNS`.
        let mut chunk: Vec<Run> = Vec::with_capacity(RESTORE_RUNS);
        let mut len = 0u64;
        frame(&mut bytes, |p| shard_payload(p, shard, index, on_disks))?;
        for (key, set) in pins.each() {
            let mut runs = set.iter();
            loop {
                chunk.extend(runs.by_ref().take(RESTORE_RUNS).cloned());
                let full = chunk.len() == RESTORE_RUNS;
                let op = Op::Restore(key, std::mem::take(&mut chunk));
                frame(&mut bytes, |p| op_payload(p, &op))?;
                if let Op::Restore(_, mut back) = op {
                    back.clear();
                    chunk = back;
                }
                out.write_all(&bytes)?;
                len = len.saturating_add(bytes.len() as u64);
                bytes.clear();
                if !full || runs.len() == 0 {
                    break;
                }
            }
        }
        out.write_all(&bytes)?;
        len = len.saturating_add(bytes.len() as u64);
        let file = out.into_inner().map_err(io::IntoInnerError::into_error)?;
        file.sync_all()?;
        std::fs::rename(&staged, &path)?;
        // The log is the snapshot now, whether or not its name is synced.
        *state = LogState {
            len,
            rewritten: len,
            stale: false,
        };
        if let Err(e) = sync_dir(&self.dir) {
            state.stale = true;
            self.broken.store(true, Ordering::Relaxed);
            return Err(e);
        }
        Ok(())
    }

    /// Removes `shard`'s log, its removal synced.
    ///
    /// # Errors
    ///
    /// The file could not be removed.
    pub(super) fn remove(&self, shard: &str) -> io::Result<()> {
        match std::fs::remove_file(self.path(shard)) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
            Ok(()) => sync_dir(&self.dir),
        }
    }

    /// Replays every log, with keys made by `intern`: cuts each at its first
    /// frame that does not check, and removes staged rewrites, logs whose
    /// first frame does not name the shard their name is the digest of,
    /// and logs that leave nothing pinned.
    ///
    /// # Errors
    ///
    /// The directory cannot be read, or a log cannot be read, cut or
    /// removed.
    pub(super) fn replay(&self) -> io::Result<Replayed> {
        // Before any log is cut or removed: a later format stops the start
        // with every log as it was.
        self.no_later_format()?;
        let mut replayed = Replayed::default();
        // ALLOC: one key a distinct blob the logs name, shared by their runs.
        let mut keys: HashSet<Arc<str>> = HashSet::new();
        // LIST: of the node's own pin directory, once at start; no S3 request.
        for entry in std::fs::read_dir(&self.dir)? {
            let entry = entry?;
            // Only files are the logs' (a directory of that name is left).
            if !entry.file_type()?.is_file() {
                continue;
            }
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.ends_with(STAGED) {
                std::fs::remove_file(&path)?;
                replayed.discarded = replayed.discarded.saturating_add(1);
                continue;
            }
            if !name.ends_with(SUFFIX) {
                continue;
            }
            match self.replay_one(&path, &mut keys, &mut replayed.torn)? {
                Some(shard) => replayed.shards.push(shard),
                None => {
                    std::fs::remove_file(&path)?;
                    replayed.discarded = replayed.discarded.saturating_add(1);
                }
            }
        }
        sync_dir(&self.dir)?;
        Ok(replayed)
    }

    /// Fails on the first log whose shard frame is of a later format.
    fn no_later_format(&self) -> io::Result<()> {
        // ALLOC: one frame's payload at a time, at most `MAX_FRAME`.
        let mut payload = Vec::new();
        // LIST: of the node's own pin directory, once at start; no S3 request.
        for entry in std::fs::read_dir(&self.dir)? {
            let entry = entry?;
            let path = entry.path();
            let ours = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(SUFFIX));
            if !ours || !entry.file_type()?.is_file() {
                continue;
            }
            let mut reader = BufReader::new(File::open(&path)?);
            if read_frame(&mut reader, &mut payload)?.is_none() {
                continue;
            }
            if let Some(Parsed::Later(version)) = parse(&payload, &mut |k| Arc::from(k)) {
                // ALLOC: one message, the start then stops.
                return Err(io::Error::other(format!(
                    "{}: a pin log of format {version}, later than this build's {VERSION}",
                    path.display()
                )));
            }
        }
        Ok(())
    }

    fn replay_one(
        &self,
        path: &Path,
        keys: &mut HashSet<Arc<str>>,
        torn: &mut u64,
    ) -> io::Result<Option<Replay>> {
        let file = File::open(path)?;
        let on_disk = file.metadata()?.len();
        let mut reader = BufReader::new(file);
        // ALLOC: one frame's payload at a time, at most `MAX_FRAME`.
        let mut payload = Vec::new();
        let mut valid = 0u64;
        let mut shard: Option<(String, Option<String>, bool)> = None;
        let mut pins = ShardPins::new();
        let mut intern = |key: &str| -> Arc<str> {
            keys.get(key).cloned().unwrap_or_else(|| {
                let key: Arc<str> = Arc::from(key);
                keys.insert(Arc::clone(&key));
                key
            })
        };
        while let Some(len) = read_frame(&mut reader, &mut payload)? {
            match (&shard, parse(&payload, &mut intern)) {
                (None, Some(Parsed::Shard(name, index, on_disks))) if self.path(&name) == path => {
                    shard = Some((name, index, on_disks));
                }
                // Never read, and never removed: what it pins is not known
                // (the check before the replay stops the start first).
                (None, Some(Parsed::Later(_))) => {
                    return Err(io::Error::other("a pin log of a later format"));
                }
                (Some(_), Some(Parsed::Op(op))) => match op {
                    Op::Apply(key, files, runs) => {
                        pins.apply(key, files, &runs);
                    }
                    Op::Release(generation) => {
                        pins.release_below(generation);
                    }
                    Op::Restore(key, runs) => pins.restore(key, runs),
                },
                _ => break,
            }
            valid = valid.saturating_add(len);
        }
        let Some((shard, index, on_disks)) = shard else {
            return Ok(None);
        };
        if valid != on_disk {
            *torn = torn.saturating_add(1);
            let file = OpenOptions::new().write(true).open(path)?;
            file.set_len(valid)?;
            file.sync_all()?;
        }
        if pins.is_empty() {
            return Ok(None);
        }
        let state = LogState {
            len: valid,
            rewritten: 0,
            stale: false,
        };
        Ok(Some((shard, index, on_disks, pins, state)))
    }
}

/// Writes a log at `path` whose shard frame is of a later format.
#[cfg(test)]
// ARITH: the version is a small constant; an overflow panics the test.
#[allow(clippy::arithmetic_side_effects)]
pub(super) fn plant_later(path: &Path) {
    let mut payload = Vec::new();
    assert!(shard_payload(&mut payload, "x/0", None, true));
    // The tag and the magic come before the version.
    payload[5] = VERSION + 1;
    let mut bytes = Vec::new();
    frame(&mut bytes, |p| {
        p.extend_from_slice(&payload);
        true
    })
    .unwrap();
    std::fs::write(path, bytes).unwrap();
}

const HEX: &[u8; 16] = b"0123456789abcdef";

fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

#[cfg(test)]
mod tests;
