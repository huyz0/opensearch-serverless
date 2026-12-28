//! The persisted state's files on the node's own disk: each write lands
//! whole and durable, or not at all.

use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use oss_stock_manager::{Files, PersistError};

/// A directory of the node's own disk, held by this process alone: two
/// processes over one directory would be one voter voting twice.
#[derive(Debug)]
pub(crate) struct DirFiles {
    dir: PathBuf,
    /// Locked for as long as this is open (the Java's `node.lock`).
    _lock: File,
}

/// The lock file, never a state file.
const LOCK: &str = "node.lock";

impl DirFiles {
    /// The files of `dir`, created if missing, locked until dropped.
    ///
    /// # Errors
    ///
    /// The directory cannot be created or synced, or another process holds
    /// its lock.
    pub(crate) fn open(dir: &Path) -> Result<Self, String> {
        let shown = dir.display();
        if !dir.is_dir() {
            fs::create_dir_all(dir).map_err(|e| format!("{shown}: {e}"))?;
            if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
                File::open(parent)
                    .and_then(|parent| parent.sync_all())
                    .map_err(|e| format!("{shown}: syncing its parent: {e}"))?;
            }
        }
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(LOCK))
            .map_err(|e| format!("{shown}: {e}"))?;
        lock.try_lock().map_err(|e| match e {
            fs::TryLockError::WouldBlock => {
                format!("{shown} is held by another process: one node keeps one state")
            }
            fs::TryLockError::Error(e) => format!("{shown}: locking {LOCK}: {e}"),
        })?;
        Ok(Self {
            dir: dir.to_path_buf(),
            _lock: lock,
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
        let written = File::create(&temporary).and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        });
        if let Err(e) = written.and_then(|()| fs::rename(&temporary, self.dir.join(name))) {
            fs::remove_file(&temporary).ok();
            return Err(failed("writing", name, &e));
        }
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
