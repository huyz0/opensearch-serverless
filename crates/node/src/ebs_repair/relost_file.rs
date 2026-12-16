//! The holdings lines a start dropped, kept on the node's own disk until
//! their copy-up ends (docs/specs/ebs-accept, EA-vi-a3): the reconcile hands
//! a chunk's lines here before it writes that chunk, so a process that
//! stops before the copy-up finds them again at its next start. One line a
//! shard, written whole (a temporary file, synced, renamed, the directory
//! synced); the file is bounded, and a chunk whose lines would pass the
//! bound is left as it is in the record.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

/// The file's name beside the local copies' directories.
pub const NAME: &str = "relost.v2";

/// The most bytes the file holds: a few thousand shards' lines.
pub const MAX_BYTES: usize = 4 << 20;

/// The lines waiting, by shard.
pub struct RelostFile {
    path: PathBuf,
    lines: Mutex<BTreeMap<String, String>>,
}

impl RelostFile {
    /// Opens the file in `dir`, reading the lines an earlier process left.
    ///
    /// # Errors
    ///
    /// The file cannot be read, or holds more than `MAX_BYTES` (4 MiB).
    pub fn open(dir: &Path) -> io::Result<Self> {
        let path = dir.join(NAME);
        let mut lines = BTreeMap::new();
        match File::open(&path) {
            Ok(file) => {
                let limit = u64::try_from(MAX_BYTES).unwrap_or(u64::MAX);
                let mut reader = BufReader::new(file.take(limit.saturating_add(1)));
                // ALLOC: one line at a time, the file bounded by MAX_BYTES.
                let mut line = String::new();
                let mut read = 0usize;
                loop {
                    line.clear();
                    let n = reader.read_line(&mut line)?;
                    if n == 0 {
                        break;
                    }
                    read = read.saturating_add(n);
                    if read > MAX_BYTES {
                        return Err(io::Error::other(format!(
                            "{} holds more than {MAX_BYTES} bytes",
                            path.display()
                        )));
                    }
                    let text = line.trim_end_matches('\n');
                    if !text.is_empty() {
                        // ALLOC: one entry a line, the file bounded by MAX_BYTES.
                        lines.insert(oss_format::holding_key(text).to_owned(), text.to_owned());
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        Ok(Self {
            path,
            lines: Mutex::new(lines),
        })
    }

    /// The lines waiting.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        // ALLOC: the lines waiting, bounded by MAX_BYTES.
        self.lines
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .cloned()
            .collect()
    }

    /// Adds `lines` and writes the file before answering true; false (the
    /// file as it was) when they would pass `MAX_BYTES` (4 MiB) or the write
    /// fails.
    pub fn keep(&self, lines: &[String]) -> bool {
        let mut held = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        // ALLOC: one copy of the lines a call, at most MAX_BYTES; a start
        // calls once a holdings chunk that drops a line.
        let mut next = held.clone();
        for line in lines {
            let shard = oss_format::holding_key(line);
            // A line naming its index is never replaced by a bare one.
            if oss_format::holding_index(line).is_none() && next.contains_key(shard) {
                continue;
            }
            // ALLOC: one entry a line, bounded by MAX_BYTES below.
            next.insert(shard.to_owned(), line.clone());
        }
        if next.len() == held.len() && next.values().eq(held.values()) {
            return true;
        }
        if size(&next) > MAX_BYTES {
            oss_obs::warn!(
                "relost lines: the file would pass its byte cap; the record keeps the chunk",
                path = &self.path.display().to_string(),
                max_bytes = MAX_BYTES
            );
            return false;
        }
        match self.write(&next) {
            Ok(()) => {
                *held = next;
                true
            }
            Err(e) => {
                oss_obs::warn!(
                    "relost lines: not written, the record keeps the chunk",
                    path = &self.path.display().to_string(),
                    why = &e.to_string()
                );
                false
            }
        }
    }

    /// Takes the lines of `shards` out, their copy-up ended.
    ///
    /// # Errors
    ///
    /// The file cannot be written; the lines stay and are tried again at
    /// the next start.
    pub fn forget(&self, shards: &[&str]) -> io::Result<()> {
        let mut held = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        // ALLOC: one copy of the lines a call, at most MAX_BYTES.
        let mut next = held.clone();
        for shard in shards {
            next.remove(*shard);
        }
        if next.len() == held.len() {
            return Ok(());
        }
        self.write(&next)?;
        *held = next;
        Ok(())
    }

    /// Writes `lines` whole in place of the file.
    fn write(&self, lines: &BTreeMap<String, String>) -> io::Result<()> {
        let dir = self.path.parent().unwrap_or_else(|| Path::new("."));
        if lines.is_empty() {
            match std::fs::remove_file(&self.path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e),
            }
            return File::open(dir)?.sync_all();
        }
        let staged = self.path.with_extension("v2.tmp");
        let mut file = File::create(&staged)?;
        for line in lines.values() {
            file.write_all(line.as_bytes())?;
            file.write_all(b"\n")?;
        }
        file.sync_all()?;
        drop(file);
        std::fs::rename(&staged, &self.path)?;
        File::open(dir)?.sync_all()
    }
}

/// The bytes `lines` take in the file.
fn size(lines: &BTreeMap<String, String>) -> usize {
    lines
        .values()
        .fold(0usize, |n, l| n.saturating_add(l.len()).saturating_add(1))
}

#[cfg(test)]
#[path = "relost_file_tests.rs"]
mod tests;
