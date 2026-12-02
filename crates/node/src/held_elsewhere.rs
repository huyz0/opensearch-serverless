//! What a writer does when it learns that another node holds a shard write
//! routing sends it: it names to that holder, in one held-shards request,
//! the readers that told it they have the shard open, so the holder pushes
//! them its commits now rather than once a reminder teaches them where the
//! shard is.
//!
//! A writer learns where a shard is held when a write or a refresh for it
//! finds the head naming another live node, once until a forward fails. The
//! readers it names are the ones it already keeps for the shard (a reader
//! tells the node write routing names, held or not). Nothing is sent when it
//! keeps none. The requests go out on one thread, from a bounded queue, so a
//! write never waits on them; a request the queue has no room for, or that
//! is lost, leaves those readers to their next reminder.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use oss_transport::actions::held::{HeldRequest, MAX_HELD_SHARDS};
use oss_transport::actions::tail::ShardRef;

use crate::held_announce::HeldLink;
use crate::push_link::Leases;
use crate::push_sender::HoldsReaders;

/// The most holders learned waiting to be told their readers.
pub const QUEUE: usize = 1024;

/// Told when this node learns another node holds a shard.
pub trait Elsewhere: Send + Sync {
    /// Shard `shard` of index `index` (with `uuid`) is held by `holder`.
    fn learned(&self, index: &str, uuid: &str, shard: u32, holder: &str);
}

/// One holder to tell.
struct Job {
    shard: ShardRef,
    holder: String,
}

/// What the worker reads from and sends through.
struct Teller<L, K> {
    readers: Arc<dyn HoldsReaders>,
    leases: L,
    link: K,
    self_id: String,
}

impl<L: Leases, K: HeldLink> Teller<L, K> {
    /// Names to the holder the readers kept for the shard, but the holder
    /// and this node; whether a request was sent.
    fn tell(&self, job: &Job) -> bool {
        let Ok(number) = u32::try_from(job.shard.shard) else {
            return false;
        };
        let mut readers = self.readers.open(&job.shard.index_name, number);
        readers.retain(|r| *r != job.holder && *r != self.self_id);
        readers.truncate(MAX_HELD_SHARDS);
        if readers.is_empty() {
            return false;
        }
        let leases = self.leases.current();
        let Some(lease) = leases
            .iter()
            .find(|l| l.node_id == job.holder && !l.revoked)
        else {
            return false;
        };
        let request = HeldRequest {
            // ALLOC: one request a holder learned, at most MAX_HELD_SHARDS readers.
            from: self.self_id.clone(),
            shards: vec![job.shard.clone()],
            commits: false,
            readers,
        };
        // A lost request leaves the readers to their next reminder.
        let _ = self.link.send(lease, &request);
        true
    }
}

/// Tells each holder learned its readers, on a thread of its own.
pub struct ReadersToHolder {
    queue: Mutex<Option<SyncSender<Job>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    dropped: AtomicU64,
    sent: Arc<AtomicU64>,
}

impl ReadersToHolder {
    /// Starts the worker of node `self_id`: readers from `readers`, holders
    /// found in `leases`, requests sent through `link`.
    ///
    /// # Errors
    ///
    /// The worker thread cannot be started.
    pub fn start<L, K>(
        readers: Arc<dyn HoldsReaders>,
        leases: L,
        link: K,
        self_id: &str,
    ) -> std::io::Result<Self>
    where
        L: Leases + Send + 'static,
        K: HeldLink + 'static,
    {
        let (tx, rx) = sync_channel::<Job>(QUEUE);
        let teller = Teller {
            readers,
            leases,
            link,
            // ALLOC: one id, once at boot.
            self_id: self_id.to_owned(),
        };
        let sent = Arc::new(AtomicU64::new(0));
        let counted = Arc::clone(&sent);
        let worker = std::thread::Builder::new()
            .name("held-elsewhere".to_owned())
            .spawn(move || Self::work(&teller, &rx, &counted))?;
        Ok(Self {
            queue: Mutex::new(Some(tx)),
            worker: Mutex::new(Some(worker)),
            dropped: AtomicU64::new(0),
            sent,
        })
    }

    fn work<L: Leases, K: HeldLink>(teller: &Teller<L, K>, rx: &Receiver<Job>, sent: &AtomicU64) {
        while let Ok(job) = rx.recv() {
            if teller.tell(&job) {
                sent.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Requests sent.
    pub fn sent(&self) -> u64 {
        self.sent.load(Ordering::Relaxed)
    }

    /// Holders learned that found the queue full.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Stops the worker after what is queued, and waits for it.
    pub fn stop(&self) {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(worker) = self
            .worker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            // A worker that panicked has nothing left to send.
            let _ = worker.join();
        }
    }
}

impl Elsewhere for ReadersToHolder {
    fn learned(&self, index: &str, uuid: &str, shard: u32, holder: &str) {
        let queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(tx) = queue.as_ref() else {
            return;
        };
        let job = Job {
            shard: ShardRef {
                // ALLOC: one name, uuid and id a holder learned, bounded by QUEUE.
                index_name: index.to_owned(),
                index_uuid: uuid.to_owned(),
                shard: i32::try_from(shard).unwrap_or(i32::MAX),
            },
            holder: holder.to_owned(),
        };
        if let Err(TrySendError::Full(_)) = tx.try_send(job) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests;
