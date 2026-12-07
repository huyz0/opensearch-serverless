//! Local copies of the shards a reader opens, kept as extents in a
//! directory of this node's disk (docs/specs/local-copy-wiring).
//!
//! S3 stays the durable copy. Each shard open hands its commit's file
//! ranges here; the extents not yet held go on a bounded queue, and one
//! background thread copies them from S3, paced, and holds them. The
//! reader's store is then a [`LocalFirst`] over S3, which reads a range
//! inside a held extent from disk. At start the index of held extents is
//! rebuilt from the directory alone.
//!
//! The extents live in the `extents` subdirectory of the configured one, so
//! a directory named by mistake loses nothing outside it at start.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use oss_blob::copy::{Extents, LocalFirst, Pace, RatePace, RelayCopier, SystemClock, plan};
use oss_blob::{BlobStore, FsStore};
use oss_mem::{MemoryBudget, Pool, Reservation};

mod rebuild;
mod worker;

#[cfg(test)]
mod tests;

/// Batches the copy queue holds; a full queue drops the next.
const QUEUE: usize = 64;

/// The subdirectory of the configured directory the extents live in.
const SUBDIR: &str = "extents";

/// The memory one held extent may take in the index: its run, its share of
/// a key of at most 1,024 bytes kept once a blob, and the map's overhead.
/// Reserved from `open_indexes` for every extent the bound allows.
pub const EXTENT_BYTES: usize = 160;

/// Failed extents remembered, so an open does not queue them again.
const FAILED_MAX: usize = 10_000;

/// How long a failed extent is not queued again.
const RETRY_AFTER: Duration = Duration::from_secs(300);

/// What a node's local copies are given (`OSS_LOCAL_COPY_*`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// The directory the copies live in.
    pub dir: PathBuf,
    /// The most bytes of extents held.
    pub bytes: u64,
    /// The most extents held.
    pub max_extents: usize,
    /// The most bytes a second the copy reads from S3.
    pub bytes_per_second: u64,
}

/// What the copies have done since the node started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Extents held at start, rebuilt from the directory.
    pub rebuilt: u64,
    /// Files deleted at start: of the wrong length, not named as an
    /// extent, or past the bounds.
    pub discarded: u64,
    /// Batches queued.
    pub queued: u64,
    /// Batches dropped because the queue was full.
    pub dropped: u64,
    /// Extents copied.
    pub copied: u64,
    /// Bytes copied.
    pub bytes: u64,
    /// Extents refused because the bounds were full.
    pub refused: u64,
    /// Extents whose copy failed; a later open queues them again.
    pub failed: u64,
}

/// One extent to copy, owning its key: `(key, offset, len)`.
type Owned = (String, u64, u64);

/// The counters the worker and the opens share, and the queued batches not
/// yet done.
#[derive(Default)]
struct Shared {
    rebuilt: AtomicU64,
    discarded: AtomicU64,
    queued: AtomicU64,
    dropped: AtomicU64,
    copied: AtomicU64,
    bytes: AtomicU64,
    refused: AtomicU64,
    failed: AtomicU64,
    pending: Mutex<u64>,
    idle: Condvar,
    /// Set when the copies close: the worker stops between extents.
    stop: AtomicBool,
    /// Extents whose copy failed, and when, at most `FAILED_MAX`.
    failures: Mutex<HashMap<Owned, Instant>>,
}

impl Shared {
    /// Remembers that `extent`'s copy failed, so opens for a while do not
    /// queue it again; when full, forgets those whose wait has passed, and
    /// past that remembers nothing more.
    fn failed(&self, extent: &Owned, now: Instant) {
        let mut failures = self.failures.lock().unwrap_or_else(PoisonError::into_inner);
        if failures.len() >= FAILED_MAX {
            failures.retain(|_, at| now.saturating_duration_since(*at) < RETRY_AFTER);
        }
        if failures.len() < FAILED_MAX {
            // ALLOC: one remembered failure, at most `FAILED_MAX`.
            failures.insert(extent.clone(), now);
        }
    }

    /// Whether `extent` failed less than `RETRY_AFTER` before `now`.
    fn waiting(&self, key: &str, offset: u64, len: u64, now: Instant) -> bool {
        let failures = self.failures.lock().unwrap_or_else(PoisonError::into_inner);
        if failures.is_empty() {
            return false;
        }
        // ALLOC: one key, only while failures are remembered.
        failures
            .get(&(key.to_owned(), offset, len))
            .is_some_and(|at| now.saturating_duration_since(*at) < RETRY_AFTER)
    }

    fn done(&self) {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        *pending = pending.saturating_sub(1);
        self.idle.notify_all();
    }
}

/// A node's local copies: the directory, the held extents, and the queue
/// to the thread that copies.
pub struct LocalCopies {
    local: Arc<FsStore>,
    extents: Arc<Extents>,
    queue: Mutex<Option<SyncSender<Vec<Owned>>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    shared: Arc<Shared>,
    _index: Reservation,
}

impl LocalCopies {
    /// Opens the copies of `settings` over `source`, the store S3 reads go
    /// through, paced at the settings' rate, with the index reserved from
    /// `budget`'s `open_indexes` pool.
    ///
    /// # Errors
    ///
    /// The pool cannot hold the index, the directory cannot be opened or
    /// listed, or the worker thread cannot start.
    pub fn start(
        settings: &Settings,
        source: Arc<dyn BlobStore>,
        budget: &MemoryBudget,
    ) -> Result<Arc<Self>, String> {
        let pace = Arc::new(RatePace::new(
            settings.bytes_per_second,
            SystemClock::default(),
        ));
        Self::start_paced(settings, source, pace, budget)
    }

    /// As [`LocalCopies::start`], paced by `pace`.
    ///
    /// # Errors
    ///
    /// As [`LocalCopies::start`].
    pub fn start_paced(
        settings: &Settings,
        source: Arc<dyn BlobStore>,
        pace: Arc<dyn Pace>,
        budget: &MemoryBudget,
    ) -> Result<Arc<Self>, String> {
        let needed = settings.max_extents.saturating_mul(EXTENT_BYTES);
        let index = budget.try_reserve(Pool::OpenIndexes, needed).map_err(|e| {
            format!(
                "the local copies' index of {} extents needs {needed} B: {e:?}",
                settings.max_extents
            )
        })?;
        let path = settings.dir.join(SUBDIR);
        let dir = path.display();
        let local = Arc::new(FsStore::new(&path).map_err(|e| format!("{dir}: {e}"))?);
        let extents = Arc::new(Extents::new(settings.max_extents).with_max_bytes(settings.bytes));
        let shared = Arc::new(Shared::default());
        rebuild::rebuild(&local, &extents, &shared).map_err(|e| format!("{dir}: {e}"))?;
        let copier = RelayCopier::new(source, pace).with_extents(Arc::clone(&extents));
        let (tx, rx) = sync_channel::<Vec<Owned>>(QUEUE);
        let (into, counters) = (Arc::clone(&local), Arc::clone(&shared));
        let worker = std::thread::Builder::new()
            .name("local-copy".to_owned())
            .spawn(move || worker::run(&rx, &copier, &into, &counters))
            .map_err(|e| format!("the local-copy thread: {e}"))?;
        Ok(Arc::new(Self {
            local,
            extents,
            queue: Mutex::new(Some(tx)),
            worker: Mutex::new(Some(worker)),
            shared,
            _index: index,
        }))
    }

    /// The reader's store: `remote` with ranges inside held extents read
    /// from disk.
    #[must_use]
    pub fn reader_store(&self, remote: Arc<dyn BlobStore>) -> Arc<dyn BlobStore> {
        Arc::new(LocalFirst::new(
            Arc::clone(&self.local),
            remote,
            Arc::clone(&self.extents),
        ))
    }

    /// The held extents.
    #[must_use]
    pub fn extents(&self) -> &Arc<Extents> {
        &self.extents
    }

    /// Queues the extents of a shard's open commit, given as its file
    /// ranges `(key, offset, len)`, that no held extent covers and whose
    /// copy did not fail lately. Never blocks: a full queue drops them, and
    /// a later open queues them again. Returns how many were queued.
    pub fn opened(&self, files: &mut dyn Iterator<Item = (&str, u64, u64)>) -> usize {
        let now = Instant::now();
        // ALLOC: one entry a file range of one commit, which its manifest bounds.
        let batch: Vec<Owned> = plan(files)
            .into_iter()
            .filter(|b| self.extents.covering(b.key, b.offset, b.len).is_none())
            .filter(|b| !self.shared.waiting(b.key, b.offset, b.len, now))
            .map(|b| (b.key.to_owned(), b.offset, b.len))
            .collect();
        if batch.is_empty() {
            return 0;
        }
        let count = batch.len();
        let queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(tx) = queue.as_ref() else {
            return 0;
        };
        // Counted before the send, so the worker's `done` never runs first.
        {
            let mut pending = self
                .shared
                .pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *pending = pending.saturating_add(1);
        }
        match tx.try_send(batch) {
            Ok(()) => {
                self.shared.queued.fetch_add(1, Ordering::Relaxed);
                count
            }
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                self.shared.dropped.fetch_add(1, Ordering::Relaxed);
                self.shared.done();
                0
            }
        }
    }

    /// Waits until every queued batch is done, at most `timeout`; whether
    /// it was.
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = Instant::now().checked_add(timeout);
        let mut pending = self
            .shared
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        while *pending > 0 {
            let left = deadline.map_or(timeout, |d| d.saturating_duration_since(Instant::now()));
            if left.is_zero() {
                return false;
            }
            pending = self
                .shared
                .idle
                .wait_timeout(pending, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }

    /// What the copies have done since start.
    #[must_use]
    pub fn stats(&self) -> Stats {
        let s = &*self.shared;
        let get = |c: &AtomicU64| c.load(Ordering::Relaxed);
        Stats {
            rebuilt: get(&s.rebuilt),
            discarded: get(&s.discarded),
            queued: get(&s.queued),
            dropped: get(&s.dropped),
            copied: get(&s.copied),
            bytes: get(&s.bytes),
            refused: get(&s.refused),
            failed: get(&s.failed),
        }
    }
}

impl Drop for LocalCopies {
    /// Stops the worker at its next extent, closes the queue and waits.
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        drop(
            self.queue
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take(),
        );
        if let Some(worker) = self
            .worker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            let _ = worker.join();
        }
    }
}
