//! Local copies of the shards a reader opens, kept as extents in a
//! directory of this node's disk (docs/specs/local-copy-wiring).
//!
//! S3 stays the durable copy. Each shard open hands its commit's file
//! ranges here; the extents not yet held go on a bounded queue, and one
//! background thread copies them from S3, paced, and holds them. The
//! reader's store is then a [`LocalFirst`](oss_blob::copy::LocalFirst) over S3, which reads a range
//! inside a held extent from disk. At start the index of held extents is
//! rebuilt from the directory alone: the `extents` subdirectory of the
//! configured one, so a directory named by mistake loses nothing outside it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use oss_blob::copy::{
    Blob, Extents, Pace, RatePace, RelayCopier, SystemClock, TwoClassPace, plan_runs,
};
use oss_blob::{BlobStore, FsStore};
use oss_mem::{MemoryBudget, Pool, Reservation};

mod disk_use;
mod evict;
mod held;
mod held_runs;
mod named;
mod peers;
mod pin_log;
mod rebuild;
mod scrub;
mod worker;

pub use peers::{
    FIRST_BYTE, LARGE_READ, MAX_ASKED, MAX_READ_THROUGH, MIN_PEER_RATE, MISSES_MAX, NoPeer, Peer,
    PeerSource, PeerStats, READ_DEADLINE, ReadPeers, ReadStats,
};
pub use scrub::{
    Cursor, Found, REPAIRS_PER_TICK, RETRY_FIRST, RETRY_MAX, Repair, SAVE_AFTER, ScrubRun,
    ScrubStats, Step,
};

#[cfg(test)]
mod tests;

/// Batches the copy queue holds; a full queue drops the next.
const QUEUE: usize = 64;

/// The subdirectory of the configured directory the extents live in.
const SUBDIR: &str = "extents";

/// The memory one extent may take: its run in the index (the key kept once
/// a blob there), its entries in what the open shards name (a shared key
/// pointer in the shard's list and a run in the key's count map), and a
/// share of the held shards' pin entries (a shared key pointer and a run in
/// a set, and a run in the pins' own count map the scrub reads, at most
/// `max_extents` * 70% of them, amortised over several extents a key), with the maps' overhead and a share of a
/// key of at most 1,024 bytes. Bounded by `max_extents`; reserved from
/// `open_indexes` for each.
pub const EXTENT_BYTES: usize = 440;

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
    /// EBS mode: answers copy confirmations on a lane of its own; `None` off.
    pub confirm: Option<ConfirmLane>,
    /// The lane drains' and repairs' confirmations run on; `None` with
    /// confirmations off.
    pub confirm_bulk: Option<ConfirmLane>,
}

/// The transport lane copy confirmations run on (`OSS_EBS_COPY_CONFIRM_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfirmLane {
    /// Worker threads.
    pub workers: usize,
    /// Confirmations that may wait for a worker; past it the answer is the
    /// transport's rejection (429).
    pub queue: usize,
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
    /// Extents whose copy failed.
    pub failed: u64,
    /// Extents failing a file's own checksum, not counted in `failed`.
    pub corrupt: u64,
    /// Extent files let go and deleted: named by no open shard any more, or
    /// given up to make room.
    pub evicted: u64,
    /// Let-go extent files that could not be deleted; the next start's
    /// rebuild finds them unheld.
    pub delete_failed: u64,
    /// Queued extents skipped because no open shard names them any more.
    pub stale: u64,
    /// Pin logs cut back at start: a crash cut an append short.
    pub torn_pins: u64,
    /// Pin log appends fsynced.
    pub pin_syncs: u64,
}

/// One extent to copy, owning its key: `(key, offset, len)`.
type Owned = (String, u64, u64);

/// A queued batch: a shard (`index/shard`), its extents and their files.
type Batch = (String, Vec<(Owned, Box<[u64]>)>);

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
    corrupt: AtomicU64,
    evicted: AtomicU64,
    delete_failed: AtomicU64,
    stale: AtomicU64,
    /// The extents the rebuild held at start, in key order: the first given
    /// up to make room while no shard names them.
    rebuilt_runs: Mutex<VecDeque<Owned>>,
    /// What the open shards name; locked before the extent index.
    named: Mutex<named::Named>,
    pending: Mutex<u64>,
    idle: Condvar,
    /// Set when the copies close: the worker stops between extents.
    stop: AtomicBool,
    /// Extents whose copy failed, and when, at most `FAILED_MAX`.
    failures: Mutex<HashMap<Owned, Instant>>,
    /// Pin logs cut short at start: a crash cut an append.
    torn_pins: AtomicU64,
    /// The held shards' pinned sets (EBS mode); locked after `named`.
    pins: Mutex<held::Pins>,
    /// Extents being copied now, by the worker or a holder: one copy of an
    /// extent at a time.
    copying: Mutex<HashSet<Owned>>,
    /// Signalled when an extent's copy is done.
    copied_one: Condvar,
    /// Copies from peers first.
    peers: peers::PeerReads,
    /// The watermarks a holder's confirmations are checked against.
    disk: disk_use::Disk,
    scrub: scrub::ScrubStats,
    /// Unit tests over plain bytes only: footers not checked.
    #[cfg(test)]
    unchecked: AtomicBool,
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

    /// `extent` as a blob to copy, each of `files` checked by its footer.
    fn blob<'a>(&self, (key, offset, len): &'a Owned, files: &'a [u64]) -> Blob<'a> {
        #[cfg(test)]
        if self.unchecked.load(Ordering::Relaxed) {
            return Blob::extent(key, *offset, *len);
        }
        Blob::files(key, *offset, *len, files)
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
    queue: Mutex<Option<SyncSender<Batch>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    /// The copiers a held shard's confirmations copy with, paced apart
    /// from the worker's.
    holders: held::Holders,
    /// The holder copiers' pace, one rate for both classes, set while the
    /// node runs.
    holder_pace: Arc<TwoClassPace<SystemClock>>,
    /// The worker's pace, when [`Self::start`] made it.
    reader_pace: std::sync::OnceLock<Arc<RatePace<SystemClock>>>,
    /// The held shards' pin logs.
    pin_files: pin_log::PinFiles,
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
        let copies =
            Self::start_paced(settings, source, Arc::clone(&pace) as Arc<dyn Pace>, budget)?;
        let _ = copies.reader_pace.set(pace);
        Ok(copies)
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
        let shared = Arc::new(Shared {
            named: Mutex::new(named::Named::new(settings.max_extents)),
            ..Shared::default()
        });
        rebuild::rebuild(&local, &extents, &shared).map_err(|e| format!("{dir}: {e}"))?;
        let pins_dir = settings.dir.join(pin_log::SUBDIR);
        let pins_shown = pins_dir.display().to_string();
        let pin_files =
            pin_log::PinFiles::new(pins_dir).map_err(|e| format!("{pins_shown}: {e}"))?;
        let torn = held::restore(&pin_files, &shared).map_err(|e| format!("{pins_shown}: {e}"))?;
        shared.torn_pins.fetch_add(torn, Ordering::Relaxed);
        let holder_pace = Arc::new(TwoClassPace::new(
            settings.bytes_per_second,
            settings.bytes_per_second,
            SystemClock::default(),
        ));
        let holders = held::Holders::new(&source, &holder_pace, &extents);
        shared
            .peers
            .set_parts(Arc::clone(&pace), Arc::clone(&extents));
        let copier = RelayCopier::new(source, pace).with_extents(Arc::clone(&extents));
        let (tx, rx) = sync_channel::<Batch>(QUEUE);
        let (into, counters) = (Arc::clone(&local), Arc::clone(&shared));
        let held = Arc::clone(&extents);
        let worker = std::thread::Builder::new()
            .name("local-copy".to_owned())
            .spawn(move || worker::run(&rx, &copier, (&into, &held), &counters))
            .map_err(|e| format!("the local-copy thread: {e}"))?;
        Ok(Arc::new(Self {
            local,
            extents,
            queue: Mutex::new(Some(tx)),
            worker: Mutex::new(Some(worker)),
            holders,
            holder_pace,
            reader_pace: std::sync::OnceLock::new(),
            pin_files,
            shared,
            _index: index,
        }))
    }

    /// Puts the rates in force (docs/specs/ebs-settings AC-6): `reader` for
    /// the shards this node opens, `holder` for the copies it keeps for
    /// others; 0 paces nothing. Drains' and repairs' copies share `holder`
    /// behind writers' with a floor, and are also capped at `reader`, the
    /// recovery rate (docs/specs/ebs-recopy-time).
    pub fn set_rates(&self, reader: u64, holder: u64) {
        if let Some(pace) = self.reader_pace.get() {
            pace.set_rate(reader);
        }
        self.holder_pace.set_rates(holder, reader);
    }

    /// The rates in force: the worker's (`None` when given its own pace)
    /// and the holder's.
    #[must_use]
    pub fn rates(&self) -> (Option<u64>, u64) {
        (
            self.reader_pace.get().map(|p| p.rate()),
            self.holder_pace.rate(),
        )
    }

    /// The held extents.
    #[must_use]
    pub fn extents(&self) -> &Arc<Extents> {
        &self.extents
    }

    /// Notes the open of `shard` (`index/shard`) at a commit whose file
    /// ranges are `files` `(key, offset, len)`: lets go of the held extents
    /// only its previous commit named, and queues those no held extent
    /// covers and whose copy did not fail lately. Never blocks: a full
    /// queue drops them, and a later open queues them again. Returns how
    /// many were queued.
    pub fn opened(&self, shard: &str, files: &mut dyn Iterator<Item = (&str, u64, u64)>) -> usize {
        let now = Instant::now();
        // ALLOC: one entry a file range of one commit, which its manifest bounds.
        let planned: Vec<(Owned, Box<[u64]>)> = plan_runs(files)
            .into_iter()
            .map(|r| ((r.key.to_owned(), r.offset, r.len), r.files.into()))
            .collect();
        {
            let mut named = self
                .shared
                .named
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            // ALLOC: one borrowed entry an extent of the commit.
            let borrowed: Vec<(&str, u64, u64)> = planned
                .iter()
                .map(|((k, o, l), _)| (k.as_str(), *o, *l))
                .collect();
            let unnamed = named.name(shard, &borrowed);
            let names = evict::let_go(&named, &unnamed, &self.extents);
            // Deleted under the lock: an open naming one again must not
            // find its file still there and hold it as copied.
            evict::delete_all(&self.local, &names, &self.shared);
        }
        let batch: Vec<(Owned, Box<[u64]>)> = planned
            .into_iter()
            .filter(|((k, o, l), _)| self.extents.covering(k, *o, *l).is_none())
            .filter(|((k, o, l), _)| !self.shared.waiting(k, *o, *l, now))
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
        // ALLOC: the shard's name with its batch.
        match tx.try_send((shard.to_owned(), batch)) {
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
            corrupt: get(&s.corrupt),
            evicted: get(&s.evicted),
            delete_failed: get(&s.delete_failed),
            stale: get(&s.stale),
            torn_pins: get(&s.torn_pins),
            pin_syncs: self.pin_files.syncs(),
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
