//! The host's files: what the persisted state needs from a directory.

use std::collections::BTreeMap;

use crate::persisted::PersistError;

/// A directory of small files the host keeps on the node's own disk.
pub trait Files {
    /// The file's bytes, or `None` when it does not exist.
    ///
    /// # Errors
    ///
    /// The file exists but cannot be read, or is larger than `limit`
    /// bytes, refused before any of it is read.
    fn read(&self, name: &str, limit: usize) -> Result<Option<Vec<u8>>, PersistError>;

    /// Replaces `name` with `bytes`, durable on return and never seen half
    /// written: the host writes a temporary file, syncs it, renames it over
    /// `name` and syncs the directory.
    ///
    /// # Errors
    ///
    /// Any step failed; what is on disk is then unknown.
    fn write_durable(&mut self, name: &str, bytes: &[u8]) -> Result<(), PersistError>;

    /// Removes `name`, if present. Need not be durable: a file left behind
    /// is removed again later.
    ///
    /// # Errors
    ///
    /// The file exists and cannot be removed.
    fn remove(&mut self, name: &str) -> Result<(), PersistError>;

    /// The names of the files present.
    ///
    /// # Errors
    ///
    /// The directory cannot be read.
    fn list(&self) -> Result<Vec<String>, PersistError>;
}

/// Files in memory, for tests and simulations: a restart keeps them.
#[derive(Debug, Clone, Default)]
pub struct MemFiles {
    files: BTreeMap<String, Vec<u8>>,
    writes: u64,
}

impl MemFiles {
    /// How many durable writes were made.
    pub fn writes(&self) -> u64 {
        self.writes
    }

    /// Replaces a file's bytes as a torn or damaged disk would.
    pub fn damage(&mut self, name: &str, bytes: Vec<u8>) {
        self.files.insert(name.to_owned(), bytes);
    }
}

impl Files for MemFiles {
    fn read(&self, name: &str, limit: usize) -> Result<Option<Vec<u8>>, PersistError> {
        match self.files.get(name) {
            Some(bytes) if bytes.len() > limit => Err(PersistError {
                message: format!("{name} is {} bytes, over {limit}", bytes.len()),
            }),
            // ALLOC: one file, at most `limit` bytes.
            found => Ok(found.cloned()),
        }
    }

    fn write_durable(&mut self, name: &str, bytes: &[u8]) -> Result<(), PersistError> {
        self.writes = self.writes.saturating_add(1);
        self.files.insert(name.to_owned(), bytes.to_vec());
        Ok(())
    }

    fn remove(&mut self, name: &str) -> Result<(), PersistError> {
        self.files.remove(name);
        Ok(())
    }

    fn list(&self) -> Result<Vec<String>, PersistError> {
        Ok(self.files.keys().cloned().collect())
    }
}
