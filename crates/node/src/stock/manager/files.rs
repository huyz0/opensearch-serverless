//! The persisted state's files on the node's own disk: each write lands
//! whole and durable, or not at all.

use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use oss_stock_manager::{Files, PersistError};

/// A directory of the node's own disk.
#[derive(Debug)]
pub(crate) struct DirFiles {
    dir: PathBuf,
}

impl DirFiles {
    /// The files of `dir`, created if missing.
    ///
    /// # Errors
    ///
    /// The directory cannot be created.
    pub(crate) fn open(dir: &Path) -> Result<Self, String> {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(Self {
            dir: dir.to_path_buf(),
        })
    }
}

fn failed(what: &str, name: &str, error: &std::io::Error) -> PersistError {
    PersistError {
        // ALLOC: one message per failed file operation.
        message: format!("{what} {name}: {error}"),
    }
}

/// The temporary name a write goes to before its rename.
const TEMPORARY: &str = ".tmp";

impl Files for DirFiles {
    fn read(&self, name: &str, limit: usize) -> Result<Option<Vec<u8>>, PersistError> {
        let mut file = match File::open(self.dir.join(name)) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(failed("reading", name, &e)),
        };
        let len = file
            .metadata()
            .map_err(|e| failed("reading", name, &e))?
            .len();
        if usize::try_from(len).map_or(true, |len| len > limit) {
            return Err(PersistError {
                message: format!("reading {name}: {len} bytes, over the limit of {limit}"),
            });
        }
        let len = usize::try_from(len).unwrap_or(limit);
        // ALLOC: one file of at most `limit` bytes, checked above.
        let mut bytes = vec![0; len];
        file.read_exact(&mut bytes)
            .map_err(|e| failed("reading", name, &e))?;
        let mut more = [0u8; 1];
        if file
            .read(&mut more)
            .map_err(|e| failed("reading", name, &e))?
            != 0
        {
            return Err(PersistError {
                message: format!("reading {name}: it grew while read"),
            });
        }
        Ok(Some(bytes))
    }

    fn write_durable(&mut self, name: &str, bytes: &[u8]) -> Result<(), PersistError> {
        // ALLOC: one path per write.
        let temporary = self.dir.join(format!("{name}{TEMPORARY}"));
        let mut file = File::create(&temporary).map_err(|e| failed("writing", name, &e))?;
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|e| failed("writing", name, &e))?;
        drop(file);
        fs::rename(&temporary, self.dir.join(name)).map_err(|e| failed("renaming", name, &e))?;
        File::open(&self.dir)
            .and_then(|dir| dir.sync_all())
            .map_err(|e| failed("syncing the directory after", name, &e))
    }

    fn remove(&mut self, name: &str) -> Result<(), PersistError> {
        match fs::remove_file(self.dir.join(name)) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(failed("removing", name, &e)),
            _ => Ok(()),
        }
    }

    fn list(&self) -> Result<Vec<String>, PersistError> {
        let what = self.dir.display().to_string();
        // LIST: the node's own local directory, never the object store.
        let entries = fs::read_dir(&self.dir).map_err(|e| failed("listing", &what, &e))?;
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| failed("listing", &what, &e))?;
            if let Ok(name) = entry.file_name().into_string() {
                // ALLOC: one name per file of the state's directory.
                names.push(name);
            }
        }
        Ok(names)
    }
}
