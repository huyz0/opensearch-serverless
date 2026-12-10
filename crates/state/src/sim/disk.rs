//! A simulated disk: bytes written are lost on a crash until synced, a
//! crash keeps a random prefix of what was not (the last byte of it
//! sometimes flipped), a created file is lost with its directory entry
//! until the directory is synced, and a sync can fail.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};

use super::rng::Rng;
use crate::disk::{Disk, DiskFile};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct Faults {
    rng: Rng,
    sync_fail: u64,
    syncs: u64,
}

#[derive(Default)]
struct Content {
    data: Vec<u8>,
    synced: usize,
}

struct SimFile {
    content: Mutex<Content>,
    faults: Arc<Mutex<Faults>>,
}

impl DiskFile for SimFile {
    fn len(&self) -> io::Result<u64> {
        Ok(u64::try_from(lock(&self.content).data.len()).unwrap_or(u64::MAX))
    }

    fn append(&self, bytes: &[u8]) -> io::Result<()> {
        lock(&self.content).data.extend_from_slice(bytes);
        Ok(())
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let c = lock(&self.content);
        let from = usize::try_from(offset).unwrap_or(usize::MAX);
        let src = from
            .checked_add(buf.len())
            .and_then(|end| c.data.get(from..end))
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "short file"))?;
        buf.copy_from_slice(src);
        Ok(())
    }

    fn sync(&self) -> io::Result<()> {
        {
            let mut f = lock(&self.faults);
            let p = f.sync_fail;
            if f.rng.chance(p) {
                return Err(io::Error::other("simulated fsync failure"));
            }
        }
        let mut c = lock(&self.content);
        c.synced = c.data.len();
        drop(c);
        let mut f = lock(&self.faults);
        f.syncs = f.syncs.saturating_add(1);
        Ok(())
    }

    fn truncate(&self, len: u64) -> io::Result<()> {
        let mut c = lock(&self.content);
        let len = usize::try_from(len).unwrap_or(usize::MAX);
        c.data.truncate(len);
        c.synced = c.synced.min(len);
        Ok(())
    }
}

struct Inner {
    files: BTreeMap<String, Arc<SimFile>>,
    durable: BTreeSet<String>,
}

/// The simulated directory of one replica. It outlives the replica's
/// process: a crash changes what it holds, a restart reads it.
pub struct SimDisk {
    inner: Mutex<Inner>,
    faults: Arc<Mutex<Faults>>,
}

impl SimDisk {
    /// An empty directory whose chance is `seed`.
    pub fn new(seed: u64) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Inner {
                files: BTreeMap::new(),
                durable: BTreeSet::new(),
            }),
            faults: Arc::new(Mutex::new(Faults {
                syncs: 0,
                rng: Rng::new(seed),
                sync_fail: 0,
            })),
        })
    }

    /// Chance in a thousand that a sync fails.
    pub fn set_sync_failure(&self, permille: u64) {
        lock(&self.faults).sync_fail = permille;
    }

    /// A crash: unsynced bytes mostly vanish (a random prefix of them
    /// stays, with `torn` in a thousand as the chance any stays), and
    /// files whose directory entry was not synced may vanish.
    pub fn crash(&self, torn: u64) {
        let mut inner = lock(&self.inner);
        let mut f = lock(&self.faults);
        let names: Vec<String> = inner.files.keys().cloned().collect();
        for name in names {
            if !inner.durable.contains(&name) && f.rng.chance(500) {
                inner.files.remove(&name);
                continue;
            }
            let Some(file) = inner.files.get(&name) else {
                continue;
            };
            let mut c = lock(&file.content);
            let unsynced = c.data.len().saturating_sub(c.synced);
            let keep = if f.rng.chance(torn) {
                usize::try_from(
                    f.rng
                        .below(u64::try_from(unsynced).unwrap_or(0).saturating_add(1)),
                )
                .unwrap_or(0)
            } else {
                0
            };
            let end = c.synced.saturating_add(keep);
            c.data.truncate(end);
            if keep > 0 && f.rng.chance(200) {
                let last = c.data.len().saturating_sub(1);
                if let Some(b) = c.data.get_mut(last) {
                    *b ^= 0x5a;
                }
            }
            // What survived is on the disk now.
            c.synced = c.data.len();
        }
        inner.durable = inner.files.keys().cloned().collect();
    }

    /// Flips one byte of a synced file, as a bad sector does.
    pub fn corrupt(&self, name: &str, at: usize) {
        let inner = lock(&self.inner);
        if let Some(file) = inner.files.get(name)
            && let Some(b) = lock(&file.content).data.get_mut(at)
        {
            *b ^= 0xff;
        }
    }

    /// How many file syncs succeeded so far, for tests.
    pub fn sync_count(&self) -> u64 {
        lock(&self.faults).syncs
    }

    /// The size of every file, for tests.
    pub fn sizes(&self) -> BTreeMap<String, usize> {
        lock(&self.inner)
            .files
            .iter()
            .map(|(n, f)| (n.clone(), lock(&f.content).data.len()))
            .collect()
    }
}

impl Disk for SimDisk {
    fn names(&self) -> io::Result<Vec<String>> {
        Ok(lock(&self.inner).files.keys().cloned().collect())
    }

    fn open(&self, name: &str, create: bool) -> io::Result<Arc<dyn DiskFile>> {
        let mut inner = lock(&self.inner);
        if create {
            if inner.files.contains_key(name) {
                return Err(io::Error::from(io::ErrorKind::AlreadyExists));
            }
            let file = Arc::new(SimFile {
                content: Mutex::new(Content::default()),
                faults: self.faults.clone(),
            });
            inner.files.insert(name.to_owned(), file.clone());
            return Ok(file);
        }
        inner
            .files
            .get(name)
            .map(|f| f.clone() as Arc<dyn DiskFile>)
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        let mut inner = lock(&self.inner);
        inner.files.remove(name);
        inner.durable.remove(name);
        Ok(())
    }

    fn sync_dir(&self) -> io::Result<()> {
        let mut inner = lock(&self.inner);
        let names: Vec<String> = inner.files.keys().cloned().collect();
        inner.durable = names.into_iter().collect();
        Ok(())
    }
}
