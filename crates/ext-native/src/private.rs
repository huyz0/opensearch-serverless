//! The private copy of a verified library: the file the loader opens is the
//! one this module wrote from the bytes that were judged, in a directory only
//! the node's user can enter, and its hash is checked again just before it is
//! loaded.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::trust::hash_reader;

/// Why a private copy was not made or is not what was verified.
#[derive(Debug)]
pub enum CopyError {
    /// The directory is readable or writable by others.
    Open(PathBuf),
    /// The file on disk no longer hashes to what was verified.
    Changed(PathBuf),
    /// The disk refused.
    Io(io::Error),
}

impl fmt::Display for CopyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open(p) => write!(f, "{} is accessible to other users", p.display()),
            Self::Changed(p) => write!(f, "{} is not the library that was verified", p.display()),
            Self::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for CopyError {}

impl From<io::Error> for CopyError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// A verified library written to a private directory.
#[derive(Debug)]
pub struct PrivateCopy {
    path: PathBuf,
    hash: String,
}

#[cfg(unix)]
fn private_dir(dir: &Path) -> Result<(), CopyError> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    if dir.exists() {
        let mode = fs::metadata(dir)?.permissions().mode();
        if mode & 0o077 != 0 {
            return Err(CopyError::Open(dir.to_path_buf()));
        }
        return Ok(());
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    Ok(())
}

#[cfg(not(unix))]
fn private_dir(dir: &Path) -> Result<(), CopyError> {
    fs::create_dir_all(dir)?;
    Ok(())
}

#[cfg(unix)]
fn create_read_only(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o500)
        .open(path)
}

#[cfg(not(unix))]
fn create_read_only(path: &Path) -> io::Result<fs::File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

impl PrivateCopy {
    /// Writes `bytes`, whose SHA-256 is `hash`, as `<dir>/<hash>.lib`. A file
    /// already there is kept when it still hashes to `hash`.
    ///
    /// # Errors
    ///
    /// [`CopyError`]: the directory is open to others, the file there is not
    /// this library, or the disk refused.
    pub fn write(dir: &Path, hash: &str, bytes: &[u8]) -> Result<Self, CopyError> {
        private_dir(dir)?;
        let path = dir.join(format!("{hash}.lib"));
        match create_read_only(&path) {
            Ok(mut file) => {
                file.write_all(bytes)?;
                file.sync_all()?;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let copy = Self {
            path,
            hash: hash.to_owned(),
        };
        copy.verify()?;
        Ok(copy)
    }

    /// Reads the copy again and checks it still hashes to what was verified;
    /// asked at every load, because a file-backed copy is trust, not
    /// containment.
    ///
    /// # Errors
    ///
    /// [`CopyError::Changed`] when it does not, or the disk refused.
    pub fn verify(&self) -> Result<(), CopyError> {
        if hash_reader(fs::File::open(&self.path)?)? == self.hash {
            Ok(())
        } else {
            Err(CopyError::Changed(self.path.clone()))
        }
    }

    /// Where the copy is.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The SHA-256 it was verified as.
    pub fn hash(&self) -> &str {
        &self.hash
    }
}
