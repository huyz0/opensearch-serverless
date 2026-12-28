//! A translog disk whose writes start failing after a budget of them, for
//! the crash tests.
// ARITH: the budget is checked above zero before it is decremented.
#![allow(clippy::arithmetic_side_effects)]

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use oss_stock_engine::translog::{MemDisk, OpenMode, TranslogDisk, TranslogFile};

/// A [`MemDisk`] whose writes start failing after a budget of them.
#[derive(Clone)]
pub struct FaultDisk {
    /// The disk underneath.
    pub inner: MemDisk,
    /// Writes left before every write fails.
    pub writes_left: Arc<AtomicUsize>,
}

impl FaultDisk {
    fn spend(&self) -> io::Result<()> {
        let left = self.writes_left.load(Ordering::SeqCst);
        if left == 0 {
            return Err(io::Error::other("injected disk failure"));
        }
        self.writes_left.store(left - 1, Ordering::SeqCst);
        Ok(())
    }
}

struct FaultFile {
    inner: Arc<dyn TranslogFile>,
    disk: FaultDisk,
}

impl TranslogFile for FaultFile {
    fn len(&self) -> io::Result<u64> {
        self.inner.len()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.inner.read_at(offset, buf)
    }
    fn write_at(&self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        self.disk.spend()?;
        self.inner.write_at(offset, bytes)
    }
    fn sync(&self) -> io::Result<()> {
        self.disk.spend()?;
        self.inner.sync()
    }
}

impl TranslogDisk for FaultDisk {
    fn open(&self, name: &str, mode: OpenMode) -> io::Result<Arc<dyn TranslogFile>> {
        if mode != OpenMode::Read {
            self.spend()?;
        }
        Ok(Arc::new(FaultFile {
            inner: self.inner.open(name, mode)?,
            disk: self.clone(),
        }))
    }
    fn exists(&self, name: &str) -> io::Result<bool> {
        self.inner.exists(name)
    }
    fn list(&self) -> io::Result<Vec<String>> {
        // LIST: passes the local test disk's listing on.
        self.inner.list()
    }
    fn remove(&self, name: &str) -> io::Result<bool> {
        self.spend()?;
        self.inner.remove(name)
    }
    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        self.spend()?;
        self.inner.rename(from, to)
    }
    fn sync_dir(&self) -> io::Result<()> {
        self.spend()?;
        self.inner.sync_dir()
    }
}
