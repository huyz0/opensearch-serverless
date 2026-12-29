//! Search on a member's `hybrid` and `ebs` copies, primary or replica:
//! the serverless reader over the bucket, built as an assembled node
//! builds it, never through `assemble()`. A copy reads the shard's
//! published commits, which the writer publishes on its timer and on a
//! refresh. The member's own reader takes each commit its writer publishes
//! at once; a copy whose writer is elsewhere reads the shard's commit
//! register again at most once a refresh interval while it is searched, as
//! a stock replica serves what its last refresh made visible.

use super::stats::Counted;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_blob::state::StateStore;
use oss_blob::{BlobStore, Shared};
use oss_format::ShardRef;
use oss_mem::{BufferPool, MemoryBudget, Pool, Reservation, SMALL_BUFFER};
use oss_transport::exception::RemoteException;

use super::super::shard_actions::{SearchAsk, Searched};
use crate::assemble::Config;
use crate::assemble_reader_store::{STORE_BUFFERS, local_copies, reader_store};
use crate::meta_registers::MetaRegisters;
use crate::search::SearchService;
use crate::writer::{CommitSink, WriterRole};

/// The most bytes a commit register read for a copy's freshness takes.
const COMMIT_BYTES: usize = 1 << 20;

/// The shortest wait between two reads of one copy's commit register: a
/// refresh interval of zero does not make every search a request.
pub(super) const FRESHEN_FLOOR: Duration = Duration::from_millis(100);

/// When a copy's register was last read, and what its commit counts.
type Read = (Instant, Option<Counted>);

/// The reader of every copy held here.
pub(crate) struct Searcher {
    service: Arc<SearchService<Shared>>,
    pub(super) budget: MemoryBudget,
    /// The shard registers, read for a copy whose writer is elsewhere.
    registers: Arc<dyn StateStore>,
    base: String,
    /// When each copy's register was last read, by (index UUID, shard),
    /// and what the commit read counts, once one was.
    read: Mutex<BTreeMap<(String, u32), Read>>,
    /// The page cache's disk records, held while it serves.
    _cache: Option<Reservation>,
}

impl Searcher {
    /// The reader over `store`, its registers as `registers` places them,
    /// configured as `config` says.
    ///
    /// # Errors
    ///
    /// No memory for its buffers or page cache.
    pub(crate) fn build(
        config: &Config,
        registers: &MetaRegisters,
        store: &Arc<dyn BlobStore>,
        budget: &MemoryBudget,
    ) -> Result<Self, String> {
        let buffers = BufferPool::new(budget, Pool::Transport, SMALL_BUFFER, STORE_BUFFERS)
            .map_err(|e| format!("the reader's buffers: {e:?}"))?;
        let (reader, _hedge) = reader_store(store, budget);
        // A member serving `ebs` reads held extents from its local copies,
        // copied from the shard's holders as each open names them.
        let (reader, copies) = local_copies(config, store, reader, budget)
            .map_err(|e| format!("the local copies: {e}"))?;
        let pooled = Arc::new(
            registers
                .pooled(Shared::new(reader), buffers)
                .with_wait(config.store_buffer_wait),
        );
        let (cache, records) = crate::page_cache_disk::build(config, budget)
            .map_err(|e| format!("the page cache: {e}"))?;
        let service = Arc::new(SearchService::new(
            pooled,
            cache,
            &config.base,
            &config.node_id,
            budget,
        ));
        if let Some(copies) = copies {
            service.set_local_copies(copies);
        }
        // An index pinning analyzer or query modules opens as on any node.
        crate::search_modules::install(&service, store, &config.base, budget);
        Ok(Self {
            service,
            budget: budget.clone(),
            registers: registers.shard_state(store),
            // ALLOC: the base, once.
            base: config.base.clone(),
            read: Mutex::default(),
            _cache: records,
        })
    }

    /// Opens a shard `role` holds here and never published as its empty
    /// commit: it answers as a stock shard before its first refresh, not as
    /// a shard not held here. A copy whose writer is elsewhere, or a held
    /// shard whose register went missing after a publish, still refuses.
    pub(crate) fn open_empty_for(&self, role: &Arc<WriterRole>) {
        let role = Arc::downgrade(role);
        let _ = self
            .service
            .set_empty_unpublished(Arc::new(move |uuid: &str, shard: u32| {
                role.upgrade().is_some_and(|role| {
                    role.held(uuid, shard) && role.newest_commit(uuid, shard).is_none()
                })
            }));
    }

    /// The local copies the reader reads through, when the member keeps any.
    pub(crate) fn local_copies(&self) -> Option<&Arc<crate::local_copy::LocalCopies>> {
        self.service.local_copies()
    }

    /// What the writer tells of each commit it publishes: this reader
    /// takes it at once.
    pub(crate) fn sink(&self) -> Arc<dyn CommitSink> {
        Arc::new(OwnTake(Arc::clone(&self.service)))
    }

    /// Reads the commit register of shard `shard` of `index` (with `uuid`)
    /// when `every` has passed since the last read, and moves this reader
    /// to it: one GET a copy an interval, only while it is searched. A
    /// read that fails leaves the reader where it is.
    pub(crate) fn freshen(&self, (index, uuid): (&str, &str), shard: u32, every: Duration) {
        let every = every.max(FRESHEN_FLOOR);
        let now = Instant::now();
        {
            let mut read = self.read.lock().unwrap_or_else(PoisonError::into_inner);
            let key = (uuid.to_owned(), shard);
            if read
                .get(&key)
                .is_some_and(|(at, _)| now.saturating_duration_since(*at) < every)
            {
                return;
            }
            // ALLOC: one entry a copy searched here, dropped when it closes.
            let counted = read.get(&key).and_then(|(_, counted)| *counted);
            read.insert(key, (now, counted));
        }
        let at = ShardRef { index, uuid, shard };
        let Ok(key) = at.manifest_key(&self.base) else {
            return;
        };
        let Ok(_held) = self.budget.try_reserve(Pool::QueryExecution, COMMIT_BYTES) else {
            return;
        };
        // ALLOC: one register's bytes, reserved above, once an interval for
        // a searched copy.
        let mut buf = vec![0u8; COMMIT_BYTES];
        if let Ok(Some(found)) = self.registers.read(&key, &mut buf)
            && let Some(commit) = buf.get(..found.len)
        {
            self.service.take_push(index, uuid, shard, commit);
            if let Some(counted) = Counted::of_manifest(commit) {
                // Only while the copy is still here: a close meanwhile
                // forgot it, and a late read must not bring it back.
                let mut read = self.read.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some((_, was)) = read.get_mut(&(uuid.to_owned(), shard)) {
                    *was = Some(counted);
                }
            }
        }
    }

    /// What the commit last read of shard `shard` of index `uuid` counts,
    /// when one was read here.
    pub(crate) fn counted(&self, uuid: &str, shard: u32) -> Option<Counted> {
        self.read
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(uuid.to_owned(), shard))
            .and_then(|(_, counted)| *counted)
    }

    /// Forgets the copy of shard `shard` of index `index` (with `uuid`):
    /// it closed here. The reader's open shard of that name goes too, so a
    /// later copy of another incarnation of the name never reads it.
    pub(crate) fn forget(&self, (index, uuid): (&str, &str), shard: u32) {
        self.read
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&(uuid.to_owned(), shard));
        let key = crate::search::open_shard::set_key(index, shard);
        let gone = self.service.lock().release(&key);
        // Dropped with the set's lock released.
        drop(gone);
    }

    /// How many shards the reader holds open.
    #[cfg(test)]
    pub(super) fn open_shards(&self) -> usize {
        self.service.open_indexes()
    }

    /// Runs `ask` on shard `shard` of the index named `index`: its hits'
    /// rows read at once, the bytes they take reserved from the query pool
    /// and held until the result is dropped.
    ///
    /// # Errors
    ///
    /// As [`super::search_answer::answer`].
    pub(crate) fn search(
        &self,
        index: &str,
        shard: u32,
        ask: &SearchAsk<'_>,
    ) -> Result<Arc<dyn Searched>, RemoteException> {
        super::search_answer::answer(&self.budget, ask, |source, grow| {
            crate::search_shard_action::run(&self.service, index, shard, source, grow)
        })
    }
}

/// The member's own reader, taking each commit its writer publishes.
struct OwnTake(Arc<SearchService<Shared>>);

impl CommitSink for OwnTake {
    fn published(&self, index: &str, uuid: &str, shard: u32, manifest: &[u8], _: bool) {
        self.0.take_own(index, uuid, shard, manifest);
    }
}
