//! The writer's own disk, whose next sync can be made to stall.

use super::*;

/// The writer's own disk: a sync sleeps once for the time set in `stall`.
pub(super) struct Stalling {
    pub(super) inner: FsDisk,
    pub(super) stall: Arc<AtomicU64>,
}

struct StallingFile {
    inner: Arc<dyn DiskFile>,
    pub(super) stall: Arc<AtomicU64>,
}

impl Disk for Stalling {
    fn names(&self) -> io::Result<Vec<String>> {
        self.inner.names()
    }

    fn open(&self, name: &str, create: bool) -> io::Result<Arc<dyn DiskFile>> {
        Ok(Arc::new(StallingFile {
            inner: self.inner.open(name, create)?,
            stall: Arc::clone(&self.stall),
        }))
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        self.inner.remove(name)
    }

    fn sync_dir(&self) -> io::Result<()> {
        self.inner.sync_dir()
    }

    fn lock(&self) -> io::Result<Option<Box<dyn Send + Sync>>> {
        self.inner.lock()
    }
}

impl DiskFile for StallingFile {
    fn len(&self) -> io::Result<u64> {
        self.inner.len()
    }

    fn append(&self, bytes: &[u8]) -> io::Result<()> {
        self.inner.append(bytes)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.inner.read_at(offset, buf)
    }

    fn sync(&self) -> io::Result<()> {
        let ms = self.stall.swap(0, Ordering::SeqCst);
        if ms > 0 {
            std::thread::sleep(Duration::from_millis(ms));
        }
        self.inner.sync()
    }

    fn truncate(&self, len: u64) -> io::Result<()> {
        self.inner.truncate(len)
    }
}
