//! Search on a member's `hybrid` and `ebs` copies, primary or replica:
//! the serverless reader over the bucket, built as an assembled node
//! builds it, never through `assemble()`. A copy reads the shard's
//! published commits, which the writer publishes on its timer and on a
//! refresh, as a stock replica serves what its last refresh made visible.

use std::io;
use std::sync::{Arc, Mutex, PoisonError};

use oss_blob::{BlobStore, Shared};
use oss_mem::{BufferPool, MemoryBudget, Pool, Reservation, SMALL_BUFFER};
use oss_reader::failure::SearchError;
use oss_reader::response::Row as Fetched;
use oss_transport::actions::search_shard::MAX_BYTES;
use oss_transport::exception::RemoteException;

use super::super::shard_actions::{Row, SearchAsk, Searched, Top, refuse};
use crate::assemble::Config;
use crate::assemble_reader_store::{STORE_BUFFERS, reader_store};
use crate::meta_registers::MetaRegisters;
use crate::search::SearchService;
use crate::search_shard_action::convert;

/// The reader of every copy held here.
pub(crate) struct Searcher {
    service: Arc<SearchService<Shared>>,
    budget: MemoryBudget,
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
        Ok(Self {
            service,
            budget: budget.clone(),
            _cache: records,
        })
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
        let mut source = convert::search_source(ask.source)
            .map_err(|e| refuse::unsupported(format!("a search source that cannot run: {e}")))?;
        source.set_now(ask.now_millis);
        let held = Mutex::new(
            self.budget
                .try_reserve(Pool::QueryExecution, 0)
                .map_err(|_| refuse::illegal_state("the query pool is full".to_owned()))?,
        );
        let grow = |bytes: usize| {
            let mut held = held.lock().unwrap_or_else(PoisonError::into_inner);
            if held.bytes().saturating_add(bytes) > MAX_BYTES {
                return Err(io::Error::other("the answer would pass its limit"));
            }
            held.try_grow(bytes)
                .map_err(|_| io::Error::other("the query pool is full"))
        };
        let found = crate::search_shard_action::run(&self.service, index, shard, &source, &grow)
            .map_err(|e| failed(&e))?;
        let held = held.into_inner().unwrap_or_else(PoisonError::into_inner);
        Ok(Arc::new(Answer {
            top: Top {
                total: found.total,
                exact: found.exact,
                max_score: found.max_score,
                // A hit sorted by fields has no score: the source reader
                // refuses sorts, so every hit here was scored.
                scores: found
                    .rows
                    .iter()
                    .map(|row| row.score.unwrap_or(f32::NAN))
                    .collect(),
                timed_out: false,
                terminated_early: found.terminated_early,
                aggregations: found.aggregations,
            },
            rows: found.rows,
            held,
        }))
    }
}

/// The reader's refusal as the stock exception a shard search fails with.
fn failed(e: &SearchError) -> RemoteException {
    let reason = e.failure.reason.clone();
    if (400..500).contains(&e.status) {
        refuse::unsupported(reason)
    } else {
        refuse::illegal_state(reason)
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
