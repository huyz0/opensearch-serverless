//! The target's file half of a recovery: `MultiFileWriter` with
//! `Store.createVerifyingOutput`, ported from
//! `indices/recovery/MultiFileWriter.java` and `index/store/Store.java` at
//! 3.10.0.
//!
//! Each file goes to a temporary name (`recovery.<id>.<name>`) chunk by
//! chunk in position order. A chunk ahead of its file's position waits
//! until the gap fills, up to a byte bound, as the source sends a few chunks
//! at once. A finished file is checked against the length and checksum it
//! was announced with, and synced. [`MultiFileWriter::rename_all`] moves the
//! finished files over their real names; dropping the writer first deletes
//! every temporary file it made.

use std::collections::{BTreeMap, HashMap};

use lucene_store::Directory;
use lucene_store::data_output::DataOutput;
use lucene_store::index_output::FsIndexOutput;
use oss_stock_wire::gateway::store::StoreFileMetadata;

use super::metadata::digest;
use crate::engine::EngineError;

/// The footer's checksum field: the last 8 bytes, outside the CRC.
const CHECKSUM_LENGTH: u64 = 8;

/// Writes the files of one recovery into a directory.
pub struct MultiFileWriter<'d> {
    dir: &'d dyn Directory,
    prefix: String,
    /// Temporary name to real name, for every file started.
    temp_names: BTreeMap<String, String>,
    /// Files started and not finished, by real name.
    writing: HashMap<String, FileWriter>,
    /// Bytes of chunks waiting for an earlier one, over every file.
    pending_bytes: usize,
    pending_limit: usize,
    renamed: bool,
}

struct FileWriter {
    md: StoreFileMetadata,
    out: Option<FsIndexOutput>,
    position: u64,
    crc: crc32fast::Hasher,
    footer: Vec<u8>,
    /// Chunks ahead of `position`, by position, each with its last flag.
    pending: BTreeMap<u64, (Vec<u8>, bool)>,
}

impl std::fmt::Debug for MultiFileWriter<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MultiFileWriter")
            .field("prefix", &self.prefix)
            .field("temp_names", &self.temp_names)
            .field("pending_bytes", &self.pending_bytes)
            .finish_non_exhaustive()
    }
}

impl<'d> MultiFileWriter<'d> {
    /// A writer into `dir` whose temporary files start with `prefix`
    /// (`recovery.<id>.`), holding at most `pending_limit` bytes of chunks
    /// that arrive ahead of their file's position.
    pub fn new(dir: &'d dyn Directory, prefix: impl Into<String>, pending_limit: usize) -> Self {
        Self {
            dir,
            prefix: prefix.into(),
            temp_names: BTreeMap::new(),
            writing: HashMap::new(),
            pending_bytes: 0,
            pending_limit,
            renamed: false,
        }
    }

    /// The temporary name of `name` (`getTempNameForFile`).
    pub fn temp_name(&self, name: &str) -> String {
        format!("{}{name}", self.prefix)
    }

    /// Bytes of chunks waiting for an earlier chunk of their file.
    pub fn pending_bytes(&self) -> usize {
        self.pending_bytes
    }

    /// `writeFileChunk`: `content` at `position` of the file `md` names.
    /// Chunks of one file may come in any order; each is written once the
    /// bytes before it are. The chunk that ends the file (by its length, or
    /// `last`) checks the file and syncs it.
    ///
    /// # Errors
    ///
    /// A chunk past the file's length or overlapping one already given, a
    /// waiting chunk over the byte bound, a file whose length or checksum is
    /// not the announced one, or the directory failing.
    pub fn write_chunk(
        &mut self,
        md: &StoreFileMetadata,
        position: u64,
        content: Vec<u8>,
        last: bool,
    ) -> Result<(), EngineError> {
        if self.renamed {
            return Err(EngineError::Recovery(
                "the recovery's files are already renamed".to_owned(),
            ));
        }
        if !self.writing.contains_key(&md.name) {
            let temp = self.temp_name(&md.name);
            if self.temp_names.contains_key(&temp) {
                return Err(EngineError::Recovery(format!(
                    "output for file [{}] has already been created",
                    md.name
                )));
            }
            // ALLOC: one entry a file of the recovery, as Java's map.
            self.temp_names.insert(temp.clone(), md.name.clone());
            let out = self.dir.create_output(&temp).map_err(engine)?;
            self.writing.insert(
                md.name.clone(),
                FileWriter {
                    md: md.clone(),
                    out: Some(out),
                    position: 0,
                    crc: crc32fast::Hasher::new(),
                    footer: Vec::with_capacity(8),
                    pending: BTreeMap::new(),
                },
            );
        }
        let Some(file) = self.writing.get_mut(&md.name) else {
            return Err(EngineError::Recovery(format!(
                "no output for file [{}]",
                md.name
            )));
        };
        let end = position.saturating_add(content.len() as u64);
        let before = file.pending.range(..=position).next_back();
        let after = file.pending.range(position..).next();
        let overlaps = before
            .is_some_and(|(p, (b, _))| p.saturating_add(b.len() as u64) > position)
            || after.is_some_and(|(p, _)| *p < end);
        if position < file.position || overlaps {
            return Err(EngineError::Recovery(format!(
                "chunk at {position} of [{}] overlaps one already written",
                md.name
            )));
        }
        if position > file.position {
            let new_pending = self.pending_bytes.saturating_add(content.len());
            if new_pending > self.pending_limit {
                return Err(EngineError::Recovery(format!(
                    "chunks waiting for earlier ones would hold {new_pending} bytes, over {}",
                    self.pending_limit
                )));
            }
            self.pending_bytes = new_pending;
            file.pending.insert(position, (content, last));
            return Ok(());
        }
        let mut done = file.write(&content, last)?;
        while !done {
            let Some(entry) = file.pending.first_entry() else {
                break;
            };
            if *entry.key() != file.position {
                break;
            }
            let (bytes, last) = entry.remove();
            self.pending_bytes = self.pending_bytes.saturating_sub(bytes.len());
            done = file.write(&bytes, last)?;
        }
        if done && let Some(file) = self.writing.remove(&md.name) {
            let waiting: usize = file.pending.values().map(|(b, _)| b.len()).sum();
            self.pending_bytes = self.pending_bytes.saturating_sub(waiting);
            if !file.pending.is_empty() {
                return Err(EngineError::Corrupted(format!(
                    "chunks of [{}] past its end: {} of them",
                    md.name,
                    file.pending.len()
                )));
            }
            let temp = self.temp_name(&md.name);
            self.dir.sync(&[temp]).map_err(engine)?;
        }
        Ok(())
    }

    /// Whether any chunk came.
    pub fn started(&self) -> bool {
        !self.temp_names.is_empty() || self.renamed
    }

    /// Every file announced finished: none is part way.
    pub fn all_finished(&self) -> bool {
        self.writing.is_empty()
    }

    /// `renameAllTempFiles` (`Store.renameTempFilesSafe`): every finished
    /// temporary file over its real name, then the directory synced.
    ///
    /// # Errors
    ///
    /// A file still part way, or the directory failing.
    pub fn rename_all(&mut self) -> Result<(), EngineError> {
        if let Some(name) = self.writing.keys().next() {
            return Err(EngineError::Recovery(format!(
                "file [{name}] is not complete"
            )));
        }
        // `renameTempFilesSafe`: every real name the target had is deleted
        // first (a directory may refuse to rename over a file), then each
        // temporary file is renamed.
        let present: std::collections::HashSet<String> =
            self.dir.list_all().map_err(engine)?.into_iter().collect();
        for name in self.temp_names.values() {
            if present.contains(name) {
                self.dir.delete_file(name).map_err(engine)?;
            }
        }
        for (temp, name) in &self.temp_names {
            self.dir.rename(temp, name).map_err(engine)?;
        }
        self.dir.sync_meta_data().map_err(engine)?;
        self.temp_names.clear();
        self.renamed = true;
        Ok(())
    }
}

impl FileWriter {
    /// Writes `bytes` at `position`; answers whether the file is complete
    /// (and checked).
    fn write(&mut self, bytes: &[u8], last: bool) -> Result<bool, EngineError> {
        let length = u64::try_from(self.md.length).unwrap_or(0);
        let end = self.position.saturating_add(bytes.len() as u64);
        if end > length {
            return Err(EngineError::Corrupted(format!(
                "write past EOF: [{}] is {length} bytes, a chunk ends at {end} (resource={})",
                self.md.name, self.md.name
            )));
        }
        let crc_end = length.saturating_sub(CHECKSUM_LENGTH);
        let in_crc = usize::try_from(crc_end.saturating_sub(self.position))
            .unwrap_or(usize::MAX)
            .min(bytes.len());
        let (body, tail) = bytes.split_at(in_crc);
        self.crc.update(body);
        // ALLOC: at most the 8 footer checksum bytes.
        self.footer.extend_from_slice(tail);
        let Some(out) = self.out.as_mut() else {
            return Err(EngineError::Recovery(format!(
                "[{}] is closed",
                self.md.name
            )));
        };
        out.write_bytes(bytes);
        self.position = end;
        if end < length && !last {
            return Ok(false);
        }
        if let Some(out) = self.out.take() {
            out.close().map_err(engine)?;
        }
        self.verify()?;
        Ok(true)
    }

    /// `LuceneVerifyingIndexOutput.verify`: the whole length written, and the
    /// footer's checksum equal to the computed one and the announced one.
    fn verify(&self) -> Result<(), EngineError> {
        let name = &self.md.name;
        let length = u64::try_from(self.md.length).unwrap_or(0);
        if length < 16 {
            return Err(EngineError::Corrupted(format!(
                "[{name}] is announced {length} bytes, shorter than its footer (resource={name})"
            )));
        }
        if self.position != length || self.footer.len() != 8 {
            return Err(EngineError::Corrupted(format!(
                "verification failed (hardware problem?) : expected=[{}] actual=[{}] footer=[?] writtenLength={} expectedLength={length} (resource={name})",
                self.md.checksum,
                digest(u64::from(self.crc.clone().finalize())),
                self.position
            )));
        }
        let mut field = [0u8; 8];
        field.copy_from_slice(&self.footer);
        let stored = digest(u64::from_be_bytes(field));
        let actual = digest(u64::from(self.crc.clone().finalize()));
        if actual != self.md.checksum || stored != self.md.checksum {
            return Err(EngineError::Corrupted(format!(
                "verification failed (hardware problem?) : expected=[{}] actual=[{actual}] footer=[{stored}] writtenLength={length} expectedLength={length} (resource={name})",
                self.md.checksum
            )));
        }
        Ok(())
    }
}

impl Drop for MultiFileWriter<'_> {
    /// `closeInternal`: open outputs closed, temporary files deleted.
    fn drop(&mut self) {
        for file in self.writing.values_mut() {
            if let Some(out) = file.out.take() {
                let _ = out.close();
            }
        }
        for temp in self.temp_names.keys() {
            // `deleteQuiet`: a file never created or gone already is fine.
            let _ = self.dir.delete_file(temp);
        }
    }
}

fn engine(e: impl std::fmt::Display) -> EngineError {
    EngineError::Engine(e.to_string())
}

#[cfg(test)]
mod tests;
