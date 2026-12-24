//! The directory a translog lives in, as a trait so tests can lose power:
//! [`FsDisk`] is the local file system, [`MemDisk`] a directory in memory
//! that a test can crash back to what was synced.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

/// How [`TranslogDisk::open`] opens a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenMode {
    /// An existing file, to read.
    Read,
    /// An existing file, to read and write.
    Write,
    /// A new file; refused if the name exists.
    CreateNew,
    /// A file emptied, or created if missing.
    Truncate,
}

/// One open file.
pub trait TranslogFile: Send + Sync {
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
    /// Fills `buf` from `offset`.
    ///
    /// # Errors
    /// The disk failed, or [`io::ErrorKind::UnexpectedEof`] when the file is
    /// shorter.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
    /// Writes `bytes` at `offset`, growing the file if they pass its end.
    ///
    /// # Errors
    /// The disk failed; part of `bytes` may have been written.
    fn write_at(&self, offset: u64, bytes: &[u8]) -> io::Result<()>;
    /// Makes everything written durable.
    ///
    /// # Errors
    /// The disk failed: what was written may be lost.
    fn sync(&self) -> io::Result<()>;
}

/// The translog's directory. Names are file names, never paths.
pub trait TranslogDisk: Send + Sync {
    /// Opens `name`.
    ///
    /// # Errors
    /// The disk failed, the file is missing ([`OpenMode::Read`],
    /// [`OpenMode::Write`]) or exists ([`OpenMode::CreateNew`]).
    fn open(&self, name: &str, mode: OpenMode) -> io::Result<Arc<dyn TranslogFile>>;
    /// Whether `name` exists.
    ///
    /// # Errors
    /// The disk failed.
    fn exists(&self, name: &str) -> io::Result<bool>;
    /// Removes `name`; `Ok(false)` when it was already gone.
    ///
    /// # Errors
    /// The disk failed.
    fn remove(&self, name: &str) -> io::Result<bool>;
    /// Renames `from` to `to` in one step, replacing `to`.
    ///
    /// # Errors
    /// The disk failed.
    fn rename(&self, from: &str, to: &str) -> io::Result<()>;
    /// Makes the directory's entries (creates, removes, renames) durable.
    ///
    /// # Errors
    /// The disk failed.
    fn sync_dir(&self) -> io::Result<()>;
}

/// A translog directory on the local file system.
#[derive(Debug, Clone)]
pub struct FsDisk {
    dir: PathBuf,
}

impl FsDisk {
    /// The translog in `dir`, created if missing.
    ///
    /// # Errors
    /// The directory cannot be created.
    pub fn new(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    fn path(&self, name: &str) -> io::Result<PathBuf> {
        if name.is_empty() || name.contains(['/', '\\']) || name == "." || name == ".." {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a file name",
            ));
        }
        Ok(self.dir.join(name))
    }
}

struct FsFile(File);

impl TranslogFile for FsFile {
    fn len(&self) -> io::Result<u64> {
        Ok(self.0.metadata()?.len())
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
                let at = offset.saturating_add(u64::try_from(done).unwrap_or(u64::MAX));
                let n = std::os::windows::fs::FileExt::seek_read(&self.0, rest, at)?;
                if n == 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                done = done.saturating_add(n);
            }
            Ok(())
        }
    }

    fn write_at(&self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        #[cfg(unix)]
        {
            std::os::unix::fs::FileExt::write_all_at(&self.0, bytes, offset)
        }
        #[cfg(windows)]
        {
            let mut done = 0usize;
            while done < bytes.len() {
                let rest = bytes.get(done..).unwrap_or_default();
                let at = offset.saturating_add(u64::try_from(done).unwrap_or(u64::MAX));
                let n = std::os::windows::fs::FileExt::seek_write(&self.0, rest, at)?;
                if n == 0 {
                    return Err(io::ErrorKind::WriteZero.into());
                }
                done = done.saturating_add(n);
            }
            Ok(())
        }
    }

    fn sync(&self) -> io::Result<()> {
        self.0.sync_all()
    }
}

impl TranslogDisk for FsDisk {
    fn open(&self, name: &str, mode: OpenMode) -> io::Result<Arc<dyn TranslogFile>> {
        let path = self.path(name)?;
        let mut options = OpenOptions::new();
        options.read(true);
        match mode {
            OpenMode::Read => {}
            OpenMode::Write => {
                options.write(true);
            }
            OpenMode::CreateNew => {
                options.write(true).create_new(true);
            }
            OpenMode::Truncate => {
                options.write(true).create(true).truncate(true);
            }
        }
        Ok(Arc::new(FsFile(options.open(path)?)))
    }

    fn exists(&self, name: &str) -> io::Result<bool> {
        self.path(name)?.try_exists()
    }

    fn remove(&self, name: &str) -> io::Result<bool> {
        match std::fs::remove_file(self.path(name)?) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        std::fs::rename(self.path(from)?, self.path(to)?)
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
}

/// A file's bytes, and what of them a power loss keeps.
#[derive(Debug, Default)]
struct MemState {
    data: Vec<u8>,
    durable: Vec<u8>,
}

#[derive(Debug, Default)]
struct MemDir {
    /// The names a reader sees now.
    live: BTreeMap<String, Arc<Mutex<MemState>>>,
    /// The names a power loss keeps: as of the last `sync_dir`.
    durable: BTreeMap<String, Arc<Mutex<MemState>>>,
}

/// A translog directory in memory. [`MemDisk::crash`] loses power: every
/// file goes back to its last `sync`, and the directory to its last
/// `sync_dir`.
#[derive(Debug, Clone, Default)]
pub struct MemDisk {
    dir: Arc<Mutex<MemDir>>,
}

fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic while holding the lock leaves plain bytes behind, still usable.
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl MemDisk {
    /// An empty directory.
    pub fn new() -> Self {
        Self::default()
    }

    /// Loses power. With `torn`, a file whose unsynced bytes extend its
    /// synced ones keeps the first half of them, as a disk that wrote some
    /// sectors before the power went. An unsynced rewrite in place, as of
    /// the 88-byte `translog.ckp`, is lost whole: like Java, the translog
    /// relies on a write within one sector being atomic.
    pub fn crash(&self, torn: bool) {
        let mut dir = guard(&self.dir);
        dir.live = dir.durable.clone();
        for state in dir.live.values() {
            let mut s = guard(state);
            if torn && s.data.starts_with(&s.durable) {
                let extra = s.data.len().saturating_sub(s.durable.len()) / 2;
                let keep = s.durable.len().saturating_add(extra);
                s.data.truncate(keep);
            } else {
                s.data = s.durable.clone();
            }
            s.durable = s.data.clone();
        }
    }

    /// The names a reader sees now, in order.
    pub fn names(&self) -> Vec<String> {
        guard(&self.dir).live.keys().cloned().collect()
    }

    /// The bytes of `name`, if it exists.
    pub fn bytes(&self, name: &str) -> Option<Vec<u8>> {
        guard(&self.dir)
            .live
            .get(name)
            .map(|s| guard(s).data.clone())
    }

    /// Puts `bytes` at `name`, synced and durable, as if found on disk.
    pub fn put(&self, name: &str, bytes: &[u8]) {
        let state = Arc::new(Mutex::new(MemState {
            data: bytes.to_vec(),
            durable: bytes.to_vec(),
        }));
        let mut dir = guard(&self.dir);
        dir.live.insert(name.to_owned(), Arc::clone(&state));
        dir.durable.insert(name.to_owned(), state);
    }
}

struct MemFile(Arc<Mutex<MemState>>);

impl TranslogFile for MemFile {
    fn len(&self) -> io::Result<u64> {
        Ok(u64::try_from(guard(&self.0).data.len()).unwrap_or(u64::MAX))
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let s = guard(&self.0);
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        let src = start
            .checked_add(buf.len())
            .and_then(|end| s.data.get(start..end))
            .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
        buf.copy_from_slice(src);
        Ok(())
    }

    fn write_at(&self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        let mut s = guard(&self.0);
        let start =
            usize::try_from(offset).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let end = start
            .checked_add(bytes.len())
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        if s.data.len() < end {
            s.data.resize(end, 0);
        }
        if let Some(dst) = s.data.get_mut(start..end) {
            dst.copy_from_slice(bytes);
        }
        Ok(())
    }

    fn sync(&self) -> io::Result<()> {
        let mut s = guard(&self.0);
        s.durable = s.data.clone();
        Ok(())
    }
}

impl TranslogDisk for MemDisk {
    fn open(&self, name: &str, mode: OpenMode) -> io::Result<Arc<dyn TranslogFile>> {
        let mut dir = guard(&self.dir);
        let state = match (mode, dir.live.get(name)) {
            (OpenMode::Read | OpenMode::Write, Some(s)) => Arc::clone(s),
            (OpenMode::Read | OpenMode::Write, None) => return Err(io::ErrorKind::NotFound.into()),
            (OpenMode::CreateNew, Some(_)) => return Err(io::ErrorKind::AlreadyExists.into()),
            (OpenMode::Truncate, Some(s)) => {
                guard(s).data.clear();
                Arc::clone(s)
            }
            (OpenMode::CreateNew | OpenMode::Truncate, None) => {
                let s = Arc::new(Mutex::new(MemState::default()));
                dir.live.insert(name.to_owned(), Arc::clone(&s));
                s
            }
        };
        Ok(Arc::new(MemFile(state)))
    }

    fn exists(&self, name: &str) -> io::Result<bool> {
        Ok(guard(&self.dir).live.contains_key(name))
    }

    fn remove(&self, name: &str) -> io::Result<bool> {
        Ok(guard(&self.dir).live.remove(name).is_some())
    }

    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        let mut dir = guard(&self.dir);
        let state = dir
            .live
            .remove(from)
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        dir.live.insert(to.to_owned(), state);
        Ok(())
    }

    fn sync_dir(&self) -> io::Result<()> {
        let mut dir = guard(&self.dir);
        dir.durable = dir.live.clone();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exercise(disk: &dyn TranslogDisk) {
        let f = disk.open("a", OpenMode::CreateNew).unwrap();
        assert!(disk.open("a", OpenMode::CreateNew).is_err());
        assert!(disk.open("b", OpenMode::Read).is_err());
        assert!(disk.open("b", OpenMode::Write).is_err());
        f.write_at(0, b"hello").unwrap();
        f.write_at(5, b" world").unwrap();
        f.write_at(0, b"J").unwrap();
        f.sync().unwrap();
        assert_eq!(f.len().unwrap(), 11);
        let mut buf = [0u8; 5];
        f.read_at(6, &mut buf).unwrap();
        assert_eq!(&buf, b"world");
        assert_eq!(
            f.read_at(7, &mut buf).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert!(disk.exists("a").unwrap());
        disk.rename("a", "b").unwrap();
        assert!(!disk.exists("a").unwrap());
        let g = disk.open("b", OpenMode::Write).unwrap();
        assert_eq!(g.len().unwrap(), 11);
        let t = disk.open("b", OpenMode::Truncate).unwrap();
        assert!(t.is_empty().unwrap());
        disk.sync_dir().unwrap();
        assert!(disk.remove("b").unwrap());
        assert!(!disk.remove("b").unwrap());
    }

    #[test]
    fn fs_and_mem_disks_behave_alike() {
        let tmp = oss_testkit::TempDir::new("stock-engine-disk");
        let fs = FsDisk::new(tmp.path()).unwrap();
        exercise(&fs);
        assert!(fs.open("../x", OpenMode::CreateNew).is_err());
        assert!(fs.exists("").is_err());
        exercise(&MemDisk::new());
    }

    #[test]
    fn a_crash_keeps_what_was_synced_and_a_torn_one_half_the_rest() {
        let disk = MemDisk::new();
        let f = disk.open("a", OpenMode::CreateNew).unwrap();
        f.write_at(0, b"abcd").unwrap();
        f.sync().unwrap();
        disk.open("lost", OpenMode::CreateNew).unwrap();
        disk.sync_dir().unwrap();
        disk.remove("lost").unwrap();
        disk.open("new", OpenMode::CreateNew).unwrap();
        f.write_at(4, b"efgh").unwrap();
        disk.crash(true);
        assert_eq!(disk.names(), ["a", "lost"]);
        assert_eq!(disk.bytes("a").unwrap(), b"abcdef");
        f.write_at(0, b"X").unwrap();
        disk.crash(true);
        assert_eq!(disk.bytes("a").unwrap(), b"abcdef");
        disk.put("p", b"zz");
        disk.crash(false);
        assert_eq!(disk.bytes("p").unwrap(), b"zz");
        assert_eq!(disk.bytes("none"), None);
    }

    #[test]
    fn a_crash_keeps_half_the_unsynced_tail_only_when_torn() {
        for (torn, extends, kept) in [(false, true, 4), (true, true, 6), (true, false, 4)] {
            let disk = MemDisk::new();
            let f = disk.open("f", OpenMode::CreateNew).unwrap();
            f.write_at(0, b"abcd").unwrap();
            f.sync().unwrap();
            disk.sync_dir().unwrap();
            if !extends {
                f.write_at(0, b"x").unwrap();
            }
            f.write_at(4, b"efgh").unwrap();
            disk.crash(torn);
            assert_eq!(
                disk.bytes("f").unwrap().len(),
                kept,
                "torn {torn} extends {extends}"
            );
        }
    }

    #[test]
    fn the_file_system_disk_refuses_paths_and_reports_what_it_holds() {
        let tmp = oss_testkit::TempDir::new("stock-engine-disk");
        let disk = FsDisk::new(tmp.path()).unwrap();
        for bad in ["", "a/b", "a\\b", ".", ".."] {
            assert_eq!(
                disk.exists(bad).unwrap_err().kind(),
                io::ErrorKind::InvalidInput,
                "{bad:?}"
            );
        }
        let f = disk.open("f", OpenMode::CreateNew).unwrap();
        assert!(f.is_empty().unwrap());
        f.write_at(0, b"x").unwrap();
        assert!(!f.is_empty().unwrap());
        std::fs::create_dir(tmp.path().join("d")).unwrap();
        assert!(
            disk.remove("d").is_err(),
            "a directory is not a missing file"
        );
        assert!(!disk.remove("missing").unwrap());
    }
}
