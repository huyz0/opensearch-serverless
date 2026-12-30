//! The frame and the generations of a stock copy's state files, as Java's
//! `MetadataStateFormat` writes them at 3.10.0 under `_state` in the copy's
//! directory: the shard state (`state-<generation>.st`) and the retention
//! leases (`retention-leases-<generation>.st`).
//!
//! A file is Lucene's codec header (`state`, version 1), the content type
//! as an int (SMILE, which Java requires), the SMILE document, and
//! Lucene's footer, whose CRC covers every byte before it. A new file is
//! written as the next generation to a temporary file, synced, renamed and
//! the directory synced; the other generations of the same prefix and any
//! temporary file left by a crash are then removed, a removal that fails
//! only logged (`writeAndCleanup`). The newest generation is the state;
//! one that does not read is an error, as Java's; one removed while it was
//! read is looked for again once.

use std::fs::{self, File};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};

use oss_format::{SmileLimits, smile_from_json, smile_to_json};

/// The directory under a copy's directory holding its state files.
pub(super) const STATE_DIR: &str = "_state";
/// The suffix of a state file's name.
const SUFFIX: &str = ".st";
/// Lucene's codec header and footer magics (`CodecUtil`).
pub(super) const HEADER_MAGIC: u32 = 0x3fd7_6c17;
pub(super) const FOOTER_MAGIC: u32 = !HEADER_MAGIC;
/// The codec name and version `MetadataStateFormat` writes.
const CODEC: &str = "state";
pub(super) const VERSION: u32 = 1;
/// `XContentType.SMILE.index()`, the only content type Java reads back.
pub(super) const SMILE: u32 = 1;
/// The footer: its magic, the algorithm id and the CRC as a long.
const FOOTER_BYTES: usize = 16;

/// One kind of state file: its name's prefix, and the SMILE limits its
/// document is read and written under, whose output bound is also the
/// largest file read.
pub(super) struct Format {
    /// The prefix of the file names, such as `state-`.
    pub(super) prefix: &'static str,
    /// The document's limits.
    pub(super) limits: SmileLimits,
}

/// The four bytes at `at` of `bytes` as a big-endian int.
fn int_at(bytes: &[u8], at: usize) -> Option<u32> {
    let four: [u8; 4] = bytes.get(at..at.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_be_bytes(four))
}

impl Format {
    /// The largest file read.
    fn max_file(&self) -> u64 {
        u64::try_from(self.limits.output_bytes).unwrap_or(u64::MAX)
    }

    /// The bytes of the file holding the JSON document `json`.
    ///
    /// # Errors
    ///
    /// A document the SMILE writer refuses.
    pub(super) fn encode(&self, json: &[u8]) -> Result<Vec<u8>, String> {
        // ALLOC: one small file a state written.
        let mut out = Vec::with_capacity(json.len().saturating_add(64));
        out.extend_from_slice(&HEADER_MAGIC.to_be_bytes());
        // A name under 128 bytes has a one-byte length.
        out.push(u8::try_from(CODEC.len()).unwrap_or(0));
        out.extend_from_slice(CODEC.as_bytes());
        out.extend_from_slice(&VERSION.to_be_bytes());
        out.extend_from_slice(&SMILE.to_be_bytes());
        smile_from_json(json, &self.limits, &mut out).map_err(|e| e.to_string())?;
        out.extend_from_slice(&FOOTER_MAGIC.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        let crc = crc32fast::hash(&out);
        out.extend_from_slice(&u64::from(crc).to_be_bytes());
        Ok(out)
    }

    /// The JSON document the file `bytes` holds.
    ///
    /// # Errors
    ///
    /// A checksum, header, content type or document that is not a state
    /// file's.
    pub(super) fn decode(&self, bytes: &[u8]) -> Result<Vec<u8>, String> {
        let body_end = bytes
            .len()
            .checked_sub(FOOTER_BYTES)
            .ok_or("too short for a footer")?;
        let crc_at = bytes.len().saturating_sub(8);
        let stored: [u8; 8] = bytes
            .get(crc_at..)
            .and_then(|b| b.try_into().ok())
            .ok_or("too short for a checksum")?;
        let covered = bytes.get(..crc_at).unwrap_or_default();
        if u64::from_be_bytes(stored) != u64::from(crc32fast::hash(covered)) {
            return Err("checksum failed".to_owned());
        }
        if int_at(bytes, body_end) != Some(FOOTER_MAGIC) {
            return Err("no codec footer".to_owned());
        }
        if int_at(bytes, 0) != Some(HEADER_MAGIC) {
            return Err("no codec header".to_owned());
        }
        let name_len = usize::from(*bytes.get(4).ok_or("no codec name")?);
        let name_end = 5usize.saturating_add(name_len);
        if bytes.get(5..name_end) != Some(CODEC.as_bytes()) {
            return Err(format!("not a [{CODEC}] codec"));
        }
        match int_at(bytes, name_end) {
            Some(VERSION) => {}
            other => return Err(format!("codec version {other:?}, not {VERSION}")),
        }
        let content_at = name_end.saturating_add(4);
        match int_at(bytes, content_at) {
            Some(SMILE) => {}
            other => return Err(format!("content type {other:?}, not SMILE")),
        }
        let smile = bytes
            .get(content_at.saturating_add(4)..body_end)
            .ok_or("no document")?;
        // ALLOC: one document a state read, bounded by the limits.
        let mut json = Vec::new();
        smile_to_json(smile, &self.limits, &mut json).map_err(|e| e.to_string())?;
        Ok(json)
    }

    /// The generation a file's `name` holds, if it is one of this format.
    fn generation(&self, name: &str) -> Option<u64> {
        name.strip_prefix(self.prefix)?
            .strip_suffix(SUFFIX)?
            .parse()
            .ok()
    }

    /// This format's files under `dir`'s state directory, by generation;
    /// none when it has no such directory.
    fn generations(&self, dir: &Path) -> io::Result<Vec<(u64, PathBuf)>> {
        let entries = match fs::read_dir(dir.join(STATE_DIR)) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        // ALLOC: one entry a state file, at most a few.
        let mut found = Vec::new();
        for entry in entries {
            let entry = entry?;
            if let Some(n) = entry.file_name().to_str().and_then(|n| self.generation(n)) {
                found.push((n, entry.path()));
            }
        }
        found.sort_unstable_by_key(|(n, _)| *n);
        Ok(found)
    }

    /// The bytes of the file at `path`, refused past the largest file.
    fn read_bounded(&self, path: &Path) -> io::Result<Vec<u8>> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        let max = self.max_file();
        if len > max {
            return Err(io::Error::other(format!(
                "{}: {len} bytes, past a state's {max}",
                path.display()
            )));
        }
        // ALLOC: one state file, at most the largest file.
        let mut bytes = vec![0; usize::try_from(len).map_err(io::Error::other)?];
        let mut file = file;
        file.read_exact(&mut bytes)?;
        Ok(bytes)
    }

    /// What `parse` reads in the JSON document of the newest generation in
    /// `dir`, `None` when it has none.
    ///
    /// # Errors
    ///
    /// The disk, or a newest file that does not read, named.
    pub(super) fn read<T>(
        &self,
        dir: &Path,
        parse: impl FnOnce(&[u8]) -> Result<T, String>,
    ) -> io::Result<Option<T>> {
        let mut again = true;
        let (newest, bytes) = loop {
            let Some((_, newest)) = self.generations(dir)?.pop() else {
                return Ok(None);
            };
            match self.read_bounded(&newest) {
                // A newer generation's write removed it after the listing.
                Err(e) if e.kind() == io::ErrorKind::NotFound && again => again = false,
                read => break (newest, read?),
            }
        };
        self.decode(&bytes)
            .and_then(|json| parse(&json))
            .map(Some)
            .map_err(|why| io::Error::other(format!("{}: {why}", newest.display())))
    }

    /// Writes the file `bytes` as the next generation in `dir` and removes
    /// the older ones, unless `same` says the newest already holds it.
    ///
    /// # Errors
    ///
    /// The disk.
    pub(super) fn write(
        &self,
        dir: &Path,
        bytes: &[u8],
        same: impl FnOnce(&[u8]) -> bool,
    ) -> io::Result<()> {
        let found = self.generations(dir)?;
        if let Some((_, newest)) = found.last()
            && self
                .read_bounded(newest)
                .ok()
                .and_then(|b| self.decode(&b).ok())
                .is_some_and(|json| same(&json))
        {
            return Ok(());
        }
        let next = found.last().map_or(0, |(n, _)| n.saturating_add(1));
        let states = dir.join(STATE_DIR);
        fs::create_dir_all(&states)?;
        let name = format!("{}{next}{SUFFIX}", self.prefix);
        let tmp = states.join(format!("{name}.tmp"));
        {
            let mut file = File::create(&tmp)?;
            file.write_all(bytes)?;
            file.sync_all()?;
        }
        fs::rename(&tmp, states.join(&name))?;
        File::open(&states)?.sync_all()?;
        // The new state is durable: what is left only takes room.
        for entry in fs::read_dir(&states)?.filter_map(Result::ok) {
            let file = entry.file_name();
            let Some(file) = file.to_str() else {
                continue;
            };
            let stale = file != name
                && file.starts_with(self.prefix)
                && (self.generation(file).is_some() || file.ends_with(".tmp"));
            if stale && let Err(e) = fs::remove_file(entry.path()) {
                oss_obs::warn!(
                    "an old stock copy state file stays",
                    prefix = self.prefix,
                    path = entry.path().display().to_string().as_str(),
                    error = e.to_string().as_str()
                );
            }
        }
        Ok(())
    }
}
