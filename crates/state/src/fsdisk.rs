//! The real disk behind [`Disk`]: one directory of files, with `fsync` for
//! files and for the directory.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use crate::disk::{Disk, DiskFile};

const LOCK: &str = ".lock";

/// A directory on the local disk.
pub struct FsDisk {
    dir: PathBuf,
    // Held for the life of the disk: a second replica on the directory
    // would interleave appends in the same log.
    _lock: File,
}

impl FsDisk {
    /// Opens `dir`, creating it (and making the creation durable) if it is
    /// missing.
    ///
    /// # Errors
    /// The directory could not be made or synced.
    pub fn open(dir: impl Into<PathBuf>) -> io::Result<Arc<Self>> {
        let dir = dir.into();
        if !dir.is_dir() {
            std::fs::create_dir_all(&dir)?;
            if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
                File::open(parent)?.sync_all()?;
            }
        }
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(LOCK))?;
        lock.try_lock().map_err(|_| {
            io::Error::new(
                io::ErrorKind::WouldBlock,
                "the directory is in use by another replica",
            )
        })?;
        Ok(Arc::new(Self { dir, _lock: lock }))
    }

    fn path(&self, name: &str) -> io::Result<PathBuf> {
        if name.is_empty() || name.contains(['/', '\\']) || name.starts_with('.') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a name is a plain file name",
            ));
        }
        Ok(self.dir.join(name))
    }
}

struct FsFile {
    file: Mutex<File>,
}

impl FsFile {
    fn with<T>(&self, f: impl FnOnce(&mut File) -> io::Result<T>) -> io::Result<T> {
        f(&mut self.file.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl DiskFile for FsFile {
    fn len(&self) -> io::Result<u64> {
        self.with(|f| Ok(f.metadata()?.len()))
    }

    fn append(&self, bytes: &[u8]) -> io::Result<()> {
        self.with(|f| f.write_all(bytes))
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.with(|f| f.read_exact_at(buf, offset))
    }

    fn sync(&self) -> io::Result<()> {
        self.with(|f| f.sync_all())
    }

    fn truncate(&self, len: u64) -> io::Result<()> {
        self.with(|f| f.set_len(len))
    }
}

impl Disk for FsDisk {
    fn names(&self) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in std::fs::read_dir(&self.dir)? {
            if let Ok(name) = entry?.file_name().into_string()
                && name != LOCK
            {
                names.push(name);
            }
        }
        names.sort();
        Ok(names)
    }

    fn open(&self, name: &str, create: bool) -> io::Result<Arc<dyn DiskFile>> {
        let path = self.path(name)?;
        let mut options = OpenOptions::new();
        options.read(true).append(true);
        if create {
            options.create_new(true);
        }
        Ok(Arc::new(FsFile {
            file: Mutex::new(options.open(path)?),
        }))
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        std::fs::remove_file(self.path(name)?)
    }

    fn sync_dir(&self) -> io::Result<()> {
        File::open(&self.dir)?.sync_all()
    }
}
