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
use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_blob::state::StateStore;
use oss_blob::{BlobStore, Shared};
use oss_format::ShardRef;
use oss_mem::{BufferPool, MemoryBudget, Pool, Reservation, SMALL_BUFFER};
use oss_reader::failure::SearchError;
use oss_reader::response::Row as Fetched;
use oss_transport::actions::search_shard::MAX_BYTES;
use oss_transport::exception::RemoteException;

use super::super::shard_actions::{Row, SearchAsk, Searched, Top, refuse};
use crate::assemble::Config;
use crate::assemble_reader_store::{STORE_BUFFERS, local_copies, reader_store};
use crate::meta_registers::MetaRegisters;
use crate::search::SearchService;
use crate::search_shard_action::convert;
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
    /// A source the reader cannot run, as an `IllegalArgumentException`;
    /// the pool full, or the shard failing, as an `IllegalStateException`.
    pub(crate) fn search(
        &self,
        index: &str,
        shard: u32,
        ask: &SearchAsk<'_>,
    ) -> Result<Arc<dyn Searched>, RemoteException> {
        let mut source = convert::search_source_sorted(ask.source, ask.sort)
            .map_err(|e| refuse::unsupported(format!("a search source that cannot run: {e}")))?;
        source.set_now(ask.now_millis);
        let full = || RemoteException::rejected("the query pool is full");
        let held = Mutex::new(
            self.budget
                .try_reserve(Pool::QueryExecution, 0)
                .map_err(|_| full())?,
        );
        let grow = |bytes: usize| {
            let mut held = held.lock().unwrap_or_else(PoisonError::into_inner);
            if held.bytes().saturating_add(bytes) > MAX_BYTES {
                return Err(io::Error::other("the answer would pass its limit"));
            }
            held.try_grow(bytes)
                .map_err(|_| io::Error::other("the query pool is full"))
        };
        let mut found =
            crate::search_shard_action::run(&self.service, index, shard, &source, &grow)
                .map_err(|e| failed(&e, ask))?;
        let sorted = match found.shapes.take() {
            Some(shapes) => Some(super::search_sort::sorted(
                &shapes,
                std::mem::take(&mut found.sort),
            )?),
            None => None,
        };
        // What the query read into beyond its rows and sort values is let go
        // of; they are held until the context is freed, and only they. The
        // query's own reservation shrinks to them, so they are never
        // uncounted.
        let mut held = held.into_inner().unwrap_or_else(PoisonError::into_inner);
        let values = sorted.as_ref().map_or(0, |s| {
            s.values
                .iter()
                .map(|v| super::search_sort::value_bytes(v))
                .fold(0usize, usize::saturating_add)
        });
        let kept = found
            .rows
            .iter()
            .map(row_bytes)
            .fold(values, usize::saturating_add);
        if kept > MAX_BYTES {
            return Err(refuse::illegal_state(
                "the answer would pass its limit".to_owned(),
            ));
        }
        match held.bytes().checked_sub(kept) {
            Some(spare) => held.shrink(spare),
            None => held
                .try_grow(kept.saturating_sub(held.bytes()))
                .map_err(|_| full())?,
        }
        let max_score = match &sorted {
            Some(sorted) => super::search_sort::max_score(sorted),
            None => found.max_score,
        };
        Ok(Arc::new(Answer {
            top: Top {
                total: found.total,
                exact: found.exact,
                max_score,
                // A hit sorted by fields carries no score, as
                // `TopFieldCollector` fills none without `track_scores`.
                scores: found
                    .rows
                    .iter()
                    .map(|row| match &sorted {
                        Some(_) => f32::NAN,
                        None => row.score.unwrap_or(f32::NAN),
                    })
                    .collect(),
                timed_out: false,
                terminated_early: found.terminated_early,
                aggregations: found.aggregations,
                sorted,
            },
            rows: found.rows,
            held,
        }))
    }
}

/// The reader's refusal as the stock exception a shard search fails with:
/// a full pool or tripped breaker is a rejection and a shard the reader
/// does not find is not held, so the coordinator tries another copy; a
/// source it cannot run is an `IllegalArgumentException`; anything else
/// an `IllegalStateException`.
fn failed(e: &SearchError, ask: &SearchAsk<'_>) -> RemoteException {
    let reason = e.failure.reason.clone();
    match e.status {
        429 => RemoteException::rejected(&reason),
        404 => refuse::not_held(ask.shard),
        400..=499 => refuse::unsupported(reason),
        _ => refuse::illegal_state(reason),
    }
}

/// The bytes a row holds.
fn row_bytes(row: &Fetched) -> usize {
    let matched = row.matched.iter().fold(0usize, |n, (name, _)| {
        n.saturating_add(name.len()).saturating_add(4)
    });
    row.id_json
        .len()
        .saturating_add(row.source.len())
        .saturating_add(matched)
}

/// The member's own reader, taking each commit its writer publishes.
struct OwnTake(Arc<SearchService<Shared>>);

impl CommitSink for OwnTake {
    fn published(&self, index: &str, uuid: &str, shard: u32, manifest: &[u8], _: bool) {
        self.0.take_own(index, uuid, shard, manifest);
    }
}

/// One shard's answer, kept until its fetch phase.
struct Answer {
    top: Top,
    rows: Vec<Fetched>,
    held: Reservation,
}

impl Searched for Answer {
    fn top(&self) -> &Top {
        &self.top
    }

    fn rows(&self, positions: &[usize]) -> Result<Vec<Row>, RemoteException> {
        // ALLOC: one row a position asked, at most the window.
        let mut rows = Vec::with_capacity(positions.len());
        for &at in positions {
            let row = self.rows.get(at).ok_or_else(|| {
                refuse::unsupported(format!("no hit at position {at} of this shard's answer"))
            })?;
            let id = serde_json::from_slice::<String>(&row.id_json)
                .map_err(|_| refuse::illegal_state("a stored id that is not text".to_owned()))?;
            rows.push(Row {
                id,
                source: row.source.clone(),
                matched: row.matched.clone(),
                // The reader's row carries no routing value yet.
                routing: None,
            });
        }
        Ok(rows)
    }

    fn bytes(&self) -> usize {
        self.held.bytes()
    }
}
