//! The files a journal writes, behind a seam so tests can model a crash:
//! [`FsDisk`] over one local directory, and in tests `MemDisk`, which
//! drops what was not synced.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;

/// One file of a journal.
pub trait DiskFile: Send + Sync {
    /// Its length.
    ///
    /// # Errors
    /// The disk failed.
    fn len(&self) -> io::Result<u64>;
    /// Whether it holds no byte.
    ///
    /// # Errors
    /// The disk failed.
    fn is_empty(&self) -> io::Result<bool> {
        Ok(self.len()? == 0)
    }
    /// Appends `bytes` at its end.
    ///
    /// # Errors
    /// The disk failed; part of `bytes` may have been written.
    fn append(&self, bytes: &[u8]) -> io::Result<()>;
    /// Fills `buf` from `offset`.
    ///
    /// # Errors
    /// The disk failed or the file is shorter.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
    /// Makes everything written durable.
    ///
    /// # Errors
    /// The disk failed: what was written may be lost.
    fn sync(&self) -> io::Result<()>;
    /// Cuts the file to `len`.
    ///
    /// # Errors
    /// The disk failed.
    fn truncate(&self, len: u64) -> io::Result<()>;
}

/// The directory a journal lives in.
pub trait Disk: Send + Sync {
    /// The names in the directory.
    ///
    /// # Errors
    /// The disk failed.
    fn names(&self) -> io::Result<Vec<String>>;
    /// Opens `name`, creating it if `create` (refused if it exists).
    ///
    /// # Errors
    /// The disk failed, or the file exists (create) or not (open).
    fn open(&self, name: &str, create: bool) -> io::Result<Arc<dyn DiskFile>>;
    /// Removes `name`.
    ///
    /// # Errors
    /// The disk failed.
    fn remove(&self, name: &str) -> io::Result<()>;
    /// Makes the directory's entries durable.
    ///
    /// # Errors
    /// The disk failed.
    fn sync_dir(&self) -> io::Result<()>;
    /// Takes the directory's exclusive lock for the life of the returned
    /// guard; `Ok(None)` if another opener holds it.
    ///
    /// # Errors
    /// The disk failed.
    fn lock(&self) -> io::Result<Option<Box<dyn Send + Sync>>>;
}

/// A journal directory on the local file system.
pub struct FsDisk {
    dir: PathBuf,
}

impl FsDisk {
    /// The journal in `dir`, created if missing.
    ///
    /// # Errors
    /// The directory cannot be created.
    pub fn new(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }
}

struct FsFile(File);

impl DiskFile for FsFile {
    fn len(&self) -> io::Result<u64> {
        Ok(self.0.metadata()?.len())
    }

    fn append(&self, bytes: &[u8]) -> io::Result<()> {
        (&self.0).write_all(bytes)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        #[cfg(unix)]
        {
            std::os::unix::fs::FileExt::read_exact_at(&self.0, buf, offset)
        }
        #[cfg(windows)]
        {
            let mut done = 0usize;
            while done < buf.len() {
                let rest = buf.get_mut(done..).unwrap_or_default();
                let at = offset.saturating_add(done as u64);
                let n = std::os::windows::fs::FileExt::seek_read(&self.0, rest, at)?;
                if n == 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                done = done.saturating_add(n);
            }
            Ok(())
        }
    }

    fn sync(&self) -> io::Result<()> {
        self.0.sync_data()
    }

    fn truncate(&self, len: u64) -> io::Result<()> {
        self.0.set_len(len)
    }
}

impl Disk for FsDisk {
    fn names(&self) -> io::Result<Vec<String>> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&self.dir)? {
            if let Some(name) = entry?.file_name().to_str() {
                out.push(name.to_owned());
            }
        }
        Ok(out)
    }

    fn open(&self, name: &str, create: bool) -> io::Result<Arc<dyn DiskFile>> {
        let file = OpenOptions::new()
            .read(true)
            .append(true)
            .create_new(create)
            .open(self.dir.join(name))?;
        Ok(Arc::new(FsFile(file)))
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        std::fs::remove_file(self.dir.join(name))
    }

    fn sync_dir(&self) -> io::Result<()> {
        #[cfg(unix)]
        {
            File::open(&self.dir)?.sync_all()
        }
        #[cfg(not(unix))]
        {
            Ok(())
        }
    }

    fn lock(&self) -> io::Result<Option<Box<dyn Send + Sync>>> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.dir.join("lock"))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Box::new(file))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e),
        }
    }
}
