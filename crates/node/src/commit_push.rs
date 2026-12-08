//! What a booted node does with each commit its writer publishes: its own
//! reader takes it at once, and the readers of the shard hear of it from a
//! worker thread, so no publish waits on a send.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::Instant;

use oss_blob::BlobStore;
use oss_types::settings::{ChoiceSetting, Scope, Setting};

use crate::held_elsewhere::Elsewhere;
use crate::push_sender::{HoldsReaders, Published, PushLink, PushSender, PushTargets};
use crate::search::SearchService;
use crate::writer::CommitSink;

/// `serverless.search.commit_push.enabled`: a writer tells the readers of a
/// shard of each commit it publishes. `auto`, the default, is on while the tail
/// overlay is off (a node's own reader always takes its own writer's commit) and
/// off when the overlay is on, where it was measured to make readers reopen cold.
pub const ENABLED: ChoiceSetting = ChoiceSetting::new(
    "serverless.search.commit_push.enabled",
    "auto",
    &["auto", "true", "false"],
    Scope::Node,
    "Tell the nodes that search a shard of each commit its writer publishes, so an open \
     reader moves to it at once instead of keeping the commit it opened on.",
);

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[ENABLED.setting()];

/// How many commits wait for the worker before one is dropped.
pub const QUEUE: usize = 256;

/// The reader of this node, which takes a commit its own writer published.
pub trait LocalTake: Send + Sync {
    /// Takes the commit of shard `shard` of `index` (with `uuid`); whether
    /// the shard is open here.
    fn take(&self, index: &str, uuid: &str, shard: u32, commit: &[u8]) -> bool;
}

impl<S: BlobStore + 'static> LocalTake for SearchService<S> {
    fn take(&self, index: &str, uuid: &str, shard: u32, commit: &[u8]) -> bool {
        self.take_own(index, uuid, shard, commit)
    }
}

/// One commit to send.
struct Job {
    index: String,
    uuid: String,
    shard: u32,
    commit: Vec<u8>,
    /// Whether only the readers of another build are told.
    other_builds_only: bool,
}

/// A node's commit sink: the local take, then the queue to the worker.
pub struct CommitPush {
    local: Arc<dyn LocalTake>,
    /// Whether every commit is sent to the other readers; else only the
    /// first one of a takeover is, and every one to the readers of another
    /// build.
    remote: bool,
    queue: Mutex<Option<SyncSender<Job>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    dropped: AtomicU64,
    readers: Arc<dyn HoldsReaders>,
    /// Told of each holder learned of a shard routed here, when set.
    elsewhere: OnceLock<Arc<dyn Elsewhere>>,
}

impl CommitPush {
    /// A sink whose worker sends through `sender`, and whose own reader is
    /// `local`.
    ///
    /// # Errors
    ///
    /// The worker thread cannot be started.
    pub fn start<T, L>(
        sender: PushSender<T, L>,
        local: Arc<dyn LocalTake>,
        remote: bool,
    ) -> std::io::Result<Arc<Self>>
    where
        T: PushTargets + Send + 'static,
        L: PushLink + Send + 'static,
    {
        let (tx, rx) = sync_channel::<Job>(QUEUE);
        let sender = Arc::new(sender);
        let working = Arc::clone(&sender);
        let worker = std::thread::Builder::new()
            .name("commit-push".to_owned())
            .spawn(move || Self::work(&working, &rx))?;
        Ok(Arc::new(Self {
            local,
            remote,
            queue: Mutex::new(Some(tx)),
            worker: Mutex::new(Some(worker)),
            dropped: AtomicU64::new(0),
            readers: sender,
            elsewhere: OnceLock::new(),
        }))
    }

    /// Sends each queued commit, and between them the unanswered pushes as
    /// they fall due; stops when the queue closes.
    fn work<T: PushTargets, L: PushLink>(sender: &PushSender<T, L>, rx: &Receiver<Job>) {
        loop {
            let job = match sender.next_retry() {
                None => match rx.recv() {
                    Ok(job) => job,
                    Err(_) => return,
                },
                Some(due) => match rx.recv_timeout(due.saturating_duration_since(Instant::now())) {
                    Ok(job) => job,
                    Err(RecvTimeoutError::Timeout) => {
                        sender.retry_due(Instant::now());
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                },
            };
            sender.published(Published {
                index: &job.index,
                uuid: &job.uuid,
                shard: job.shard,
                commit: &job.commit,
                mapping_version: -1,
                settings_version: -1,
                other_builds_only: job.other_builds_only,
            });
            // A steady queue never times out: resends fall due between jobs too.
            sender.retry_due(Instant::now());
        }
    }

    /// Where readers that tell this writer they have a shard open are kept.
    pub fn readers(&self) -> Arc<dyn HoldsReaders> {
        Arc::clone(&self.readers)
    }

    /// Names the readers of each shard routed here to the node this node
    /// learns holds it, through `elsewhere`. False, and nothing changed,
    /// when one is set already.
    pub fn set_elsewhere(&self, elsewhere: Arc<dyn Elsewhere>) -> bool {
        self.elsewhere.set(elsewhere).is_ok()
    }

    /// How many commits were dropped because the queue was full.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Stops the worker after what is queued, and waits for it.
    pub fn stop(&self) {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let worker = self
            .worker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(worker) = worker {
            let _ = worker.join();
        }
    }
}

impl CommitSink for CommitPush {
    fn open_readers(&self, index: &str, shard: u32) -> Vec<String> {
        self.readers.open(index, shard)
    }

    fn holds(&self, index: &str, shard: u32, reader: &str) {
        self.readers.holds(index, shard, reader);
    }

    fn held_elsewhere(&self, index: &str, uuid: &str, shard: u32, holder: &str) {
        if let Some(elsewhere) = self.elsewhere.get() {
            elsewhere.learned(index, uuid, shard, holder);
        }
    }

    fn published(&self, index: &str, uuid: &str, shard: u32, manifest: &[u8], taken_over: bool) {
        // Nothing pushes to oneself: the node that owns a shard serves
        // searches of it too.
        self.local.take(index, uuid, shard, manifest);
        // Without the send to every reader, a reader of this build still gets
        // only a takeover's first commit (its overlay serves the rest); a
        // reader of another build cannot read the overlay, so it gets every
        // one.
        let other_builds_only = !self.remote && !taken_over;
        let queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(tx) = queue.as_ref() else {
            return;
        };
        let job = Job {
            // ALLOC: one name and one uuid a publish, bounded by the queue.
            index: index.to_owned(),
            uuid: uuid.to_owned(),
            shard,
            // ALLOC: one commit a publish, at most MAX_NEWEST_BYTES.
            commit: manifest.to_vec(),
            other_builds_only,
        };
        if let Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) = tx.try_send(job) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests;
