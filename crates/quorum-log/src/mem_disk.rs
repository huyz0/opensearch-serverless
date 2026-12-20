//! A journal directory in memory that models a crash: a file's bytes
//! survive only up to its last sync, and a created or removed name only
//! once the directory was synced. Any mutating call can be made to fail.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::disk::{Disk, DiskFile};

#[derive(Default)]
struct Node {
    synced: Vec<u8>,
    current: Vec<u8>,
}

type Shared = Arc<Mutex<Node>>;

#[derive(Default)]
struct Inner {
    dir: HashMap<String, Shared>,
    durable: HashMap<String, Shared>,
    ops: u64,
    fail_from: Option<u64>,
    fail_once: Option<u64>,
    locked: bool,
    syncs: u64,
}

impl Inner {
    /// Counts a mutating call; fails it if planted.
    fn tick(&mut self) -> io::Result<()> {
        self.ops = self.ops.saturating_add(1);
        let dead = self.fail_from.is_some_and(|n| self.ops >= n);
        if dead || self.fail_once == Some(self.ops) {
            return Err(io::Error::other("planted disk failure"));
        }
        Ok(())
    }
}

/// A shared handle on one modelled directory.
#[derive(Clone, Default)]
pub(crate) struct MemDisk(Arc<Mutex<Inner>>);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl MemDisk {
    /// Mutating calls made so far.
    pub(crate) fn ops(&self) -> u64 {
        lock(&self.0).ops
    }

    /// File syncs made so far.
    pub(crate) fn syncs(&self) -> u64 {
        lock(&self.0).syncs
    }

    /// Every mutating call from the `n`th (counted from 1) fails.
    pub(crate) fn fail_from(&self, n: u64) {
        lock(&self.0).fail_from = Some(n);
    }

    /// The `n`th mutating call from now fails, and no other.
    pub(crate) fn fail_next(&self, n: u64) {
        let mut inner = lock(&self.0);
        inner.fail_once = Some(inner.ops.saturating_add(n));
    }

    /// A crash: names and bytes fall back to what was synced, the lock
    /// is released and planted failures are cleared.
    pub(crate) fn crash(&self) {
        let mut inner = lock(&self.0);
        let mut dir = HashMap::new();
        for (name, node) in &inner.durable {
            let synced = lock(node).synced.clone();
            let fresh = Node {
                synced: synced.clone(),
                current: synced,
            };
            dir.insert(name.clone(), Arc::new(Mutex::new(fresh)));
        }
        *inner = Inner {
            durable: dir.clone(),
            dir,
            ..Inner::default()
        };
    }

    /// A file's current bytes, for planting damage.
    pub(crate) fn with_file(&self, name: &str, f: impl FnOnce(&mut Vec<u8>)) {
        let inner = lock(&self.0);
        if let Some(node) = inner.dir.get(name) {
            let mut node = lock(node);
            f(&mut node.current);
            node.synced = node.current.clone();
        }
    }

    /// Removes a name at once, durably (a lost file).
    pub(crate) fn lose(&self, name: &str) {
        let mut inner = lock(&self.0);
        inner.dir.remove(name);
        inner.durable.remove(name);
    }
}

struct MemFile {
    disk: MemDisk,
    node: Shared,
}

impl DiskFile for MemFile {
    fn len(&self) -> io::Result<u64> {
        Ok(lock(&self.node).current.len() as u64)
    }

    fn append(&self, bytes: &[u8]) -> io::Result<()> {
        lock(&self.disk.0).tick()?;
        lock(&self.node).current.extend_from_slice(bytes);
        Ok(())
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let node = lock(&self.node);
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        let src = node
            .current
            .get(start..start.saturating_add(buf.len()))
            .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
        buf.copy_from_slice(src);
        Ok(())
    }

    fn sync(&self) -> io::Result<()> {
        let mut inner = lock(&self.disk.0);
        inner.tick()?;
        inner.syncs = inner.syncs.saturating_add(1);
        let mut node = lock(&self.node);
        node.synced = node.current.clone();
        Ok(())
    }

    fn truncate(&self, len: u64) -> io::Result<()> {
        lock(&self.disk.0).tick()?;
        let len = usize::try_from(len).unwrap_or(usize::MAX);
        lock(&self.node).current.truncate(len);
        Ok(())
    }
}

struct Held(MemDisk);

impl Drop for Held {
    fn drop(&mut self) {
        lock(&(self.0).0).locked = false;
    }
}

impl Disk for MemDisk {
    fn names(&self) -> io::Result<Vec<String>> {
        Ok(lock(&self.0).dir.keys().cloned().collect())
    }

    fn open(&self, name: &str, create: bool) -> io::Result<Arc<dyn DiskFile>> {
        let mut inner = lock(&self.0);
        let node = if create {
            if inner.dir.contains_key(name) {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            inner.tick()?;
            let node = Shared::default();
            inner.dir.insert(name.to_owned(), node.clone());
            node
        } else {
            inner
                .dir
                .get(name)
                .cloned()
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?
        };
        Ok(Arc::new(MemFile {
            disk: self.clone(),
            node,
        }))
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        let mut inner = lock(&self.0);
        inner.tick()?;
        inner
            .dir
            .remove(name)
            .map(|_| ())
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }

    fn sync_dir(&self) -> io::Result<()> {
        let mut inner = lock(&self.0);
        inner.tick()?;
        inner.durable = inner.dir.clone();
        Ok(())
    }

    fn lock(&self) -> io::Result<Option<Box<dyn Send + Sync>>> {
        let mut inner = lock(&self.0);
        if inner.locked {
            return Ok(None);
        }
        inner.locked = true;
        Ok(Some(Box::new(Held(self.clone()))))
    }
}
