//! Replaying the pin logs at start: every log's first frame checked for a
//! later format before any is touched, then each log read, cut at a crash's
//! short append, or kept as it is when damaged in a way that may lose a
//! shard on node disks (docs/specs/ebs-accept, EA-vi design). A crash's
//! cut append ends the file: the frame it started runs past the end, or
//! what follows its head is zeros (pages written and not synced). Any other
//! frame that does not check is damage. A length flipped to run past the
//! end reads as a cut append, and two appends not yet synced of which a
//! crash lost the first's middle page read as damage.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;

use oss_cluster::pins::ShardPins;

use super::codec::{Parsed, VERSION, parse, read_frame};
use super::{LogState, Op, PinFiles, Replay, Replayed, STAGED, SUFFIX, sync_dir};

impl PinFiles {
    /// Replays every log, with keys made by `intern`: cuts each at its first
    /// frame that does not check when that is a crash's cut append, or when
    /// the log is a hybrid shard's, and removes staged rewrites, logs whose
    /// first frame does not name the shard their name is the digest of,
    /// and logs that leave nothing pinned.
    ///
    /// # Errors
    ///
    /// The directory cannot be read, or a log cannot be read, cut or
    /// removed; a log is of a later format; or a log that may be a shard's
    /// on node disks is damaged (kept whole).
    pub(in crate::local_copy) fn replay(&self) -> io::Result<Replayed> {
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
        // The first frame names another shard: a log not this name's.
        let mut misnamed = false;
        let mut intern = |key: &str| -> Arc<str> {
            keys.get(key).cloned().unwrap_or_else(|| {
                let key: Arc<str> = Arc::from(key);
                keys.insert(Arc::clone(&key));
                key
            })
        };
        while let Some(len) = read_frame(&mut reader, &mut payload)? {
            match (&shard, parse(&payload, &mut intern)) {
                (None, Some(Parsed::Shard(name, index, on_disks))) => {
                    if self.path(&name) != path {
                        misnamed = true;
                        break;
                    }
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
                    Op::Claimed(key) => pins.restore_claim(key),
                },
                _ => break,
            }
            valid = valid.saturating_add(len);
        }
        // Damage, not a crash's cut append, in a log that may pin a shard
        // on node disks stops the start, the log kept as it is.
        let may_be_on_disks = shard.as_ref().is_none_or(|(_, _, on_disks)| *on_disks);
        if valid != on_disk && !misnamed && may_be_on_disks && damaged(path, valid, on_disk)? {
            // ALLOC: one message, the start then stops.
            return Err(io::Error::other(format!(
                "{}: the frame at byte {valid} is damaged and is no cut append; the log is kept. \
                 Moving it away gives up the pins of files that may be the only copies of a \
                 shard on node disks: first copy the shard to other nodes",
                path.display()
            )));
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

/// Whether the frame at byte `at` of `path`, `len` bytes long, which does
/// not check, is damage rather than a crash's cut append: its head is
/// whole, the length it names ends within the file, and a byte after the
/// head is not zero.
fn damaged(path: &Path, at: u64, len: u64) -> io::Result<bool> {
    let mut reader = BufReader::new(File::open(path)?);
    reader.seek(SeekFrom::Start(at))?;
    let mut head = [0u8; 8];
    if reader.read_exact(&mut head).is_err() {
        return Ok(false);
    }
    let [l0, l1, l2, l3, ..] = head;
    let frame = u64::from(u32::from_le_bytes([l0, l1, l2, l3]));
    if at.saturating_add(8).saturating_add(frame) > len {
        return Ok(false);
    }
    let mut buf = [0u8; 4096];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            return Ok(false);
        }
        if buf.get(..n).is_some_and(|b| b.iter().any(|&x| x != 0)) {
            return Ok(true);
        }
    }
}
