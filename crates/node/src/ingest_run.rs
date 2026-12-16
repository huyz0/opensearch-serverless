//! The pipelines a bulk or a document write runs, read from the ingest
//! pipeline set.
//!
//! A request makes one [`Run`]; the first pipeline it names reads the set
//! through the node's snapshot cache (one GET of the marker when the set is
//! unchanged), and every later item of the request reuses that snapshot and
//! the pipelines compiled from it, so a bulk costs one read, not one an item.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use oss_blob::BlobStore;
use oss_coordinator::ingest::{GeoLookup, Pipeline, Pipelines};
use oss_format::DocKind;
use oss_mem::{MemoryBudget, Pool, Reservation};
use oss_meta::{DocSet, DocSetCache, DocSnapshot, MetaError};
use oss_writer::bulk::{Ingest, IngestError};

/// One request's address lookups for the `ip2geo` processor.
pub trait RequestLookup: GeoLookup {
    /// The lookups it answered with nothing, for a bound.
    fn skipped(&self) -> u64;
}

/// Makes the lookups of each request.
pub trait GeoSource: Send + Sync {
    /// The lookups of one request.
    fn request(&self) -> Box<dyn RequestLookup>;
}

/// The ingest pipeline set and what the node keeps of it.
pub struct IngestPipelines {
    docs: DocSet,
    cache: DocSetCache,
    buffer_bytes: usize,
    geo: Option<Arc<dyn GeoSource>>,
}

impl IngestPipelines {
    /// The set under `base` in `store`; a run reads it through two buffers
    /// of `buffer_bytes`, which the caller reserves ([`Self::reserve_bytes`]).
    ///
    /// # Errors
    ///
    /// [`MetaError`] for a base that is not empty and does not end in `/`.
    pub fn open(
        store: &Arc<dyn BlobStore>,
        base: &str,
        buffer_bytes: usize,
    ) -> Result<Arc<Self>, MetaError> {
        // ALLOC: one holder, once, at boot.
        Ok(Arc::new(Self {
            docs: DocSet::new(Arc::clone(store), base, DocKind::IngestPipeline)?,
            cache: DocSetCache::new(),
            buffer_bytes,
            geo: None,
        }))
    }

    /// The same set whose `ip2geo` processors look addresses up in `geo`.
    ///
    /// # Errors
    ///
    /// [`MetaError`] for a base that is not empty and does not end in `/`.
    pub fn open_with_geo(
        store: &Arc<dyn BlobStore>,
        base: &str,
        buffer_bytes: usize,
        geo: Arc<dyn GeoSource>,
    ) -> Result<Arc<Self>, MetaError> {
        // ALLOC: one holder, once, at boot.
        Ok(Arc::new(Self {
            docs: DocSet::new(Arc::clone(store), base, DocKind::IngestPipeline)?,
            cache: DocSetCache::new(),
            buffer_bytes,
            geo: Some(geo),
        }))
    }

    /// The set the node's configuration asks for: none when pipelines are
    /// off, and with `ip2geo` lookups where the node has them.
    #[cfg(feature = "reader")]
    pub(crate) fn configured(
        config: &crate::assemble::Config,
        store: &Arc<dyn BlobStore>,
    ) -> Result<Option<Arc<Self>>, crate::assemble::AssembleError> {
        if !config.ingest_pipelines {
            return Ok(None);
        }
        #[cfg(feature = "coordinator")]
        let opened = crate::ip2geo::open_ingest(
            store,
            &config.base,
            config.pit_buffer_bytes,
            config.geo_max_buckets,
        );
        #[cfg(not(feature = "coordinator"))]
        let opened =
            Self::open(store, &config.base, config.pit_buffer_bytes).map_err(|e| e.to_string());
        opened
            .map(Some)
            .map_err(crate::assemble::AssembleError::Store)
    }

    /// What a run holds while it reads: its two buffers.
    pub fn reserve_bytes(&self) -> usize {
        self.marker_bytes().saturating_add(self.body_bytes())
    }

    /// The marker buffer: the most a marker can be, or the buffer if less.
    fn marker_bytes(&self) -> usize {
        self.buffer_bytes.min(oss_format::MAX_DOC_SET_MARKER_BYTES)
    }

    /// The body buffer: the most a document can be, or the buffer if less.
    fn body_bytes(&self) -> usize {
        self.buffer_bytes.min(oss_format::MAX_DOC_BYTES)
    }

    /// A run for one request whose two buffers the caller has reserved.
    pub fn run(&self) -> Run<'_> {
        Run {
            set: self,
            budget: None,
            held: None,
            snapshot: None,
            pipelines: None,
            geo: self.geo.as_ref().map(|g| g.request()),
        }
    }
}

impl IngestPipelines {
    /// A run for one request that takes its two buffers from the
    /// request-body pool of `budget` when it first reads the set, and gives
    /// them back when it ends. A request that runs no pipeline holds
    /// nothing, so turning pipelines on costs a write no memory.
    pub fn run_in(&self, budget: MemoryBudget) -> Run<'_> {
        let mut run = self.run();
        run.budget = Some(budget);
        run
    }
}

/// What a name resolved to: nothing stored, a pipeline, or why it does not compile.
type Compiled = Option<Result<Arc<Pipeline>, String>>;

/// The stored pipelines of one snapshot, compiled on first use, for the
/// `pipeline` processor and for the pipelines a request names.
pub struct SnapshotPipelines {
    snapshot: Arc<DocSnapshot>,
    compiled: Mutex<HashMap<String, Compiled>>,
}

impl SnapshotPipelines {
    /// The pipelines of `snapshot`.
    pub fn new(snapshot: Arc<DocSnapshot>) -> Self {
        Self {
            snapshot,
            // ALLOC: one entry a pipeline the request runs.
            compiled: Mutex::new(HashMap::new()),
        }
    }
}

impl Pipelines for SnapshotPipelines {
    fn get(&self, name: &str) -> Option<Result<Arc<Pipeline>, String>> {
        let mut compiled = self
            .compiled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !compiled.contains_key(name) {
            let made = self
                .snapshot
                .get(name)
                // ALLOC: one pipeline, compiled once a request.
                .map(|definition| Pipeline::compile(definition).map(Arc::new));
            // ALLOC: one entry a pipeline the request runs.
            compiled.insert(name.to_owned(), made);
        }
        compiled.get(name).cloned().flatten()
    }
}

/// One request's pipelines.
pub struct Run<'a> {
    set: &'a IngestPipelines,
    budget: Option<MemoryBudget>,
    held: Option<Reservation>,
    snapshot: Option<Arc<DocSnapshot>>,
    pipelines: Option<SnapshotPipelines>,
    geo: Option<Box<dyn RequestLookup>>,
}

impl Run<'_> {
    /// How many addresses of this request the ip2geo bound skipped.
    pub fn geo_skipped(&self) -> u64 {
        self.geo.as_ref().map_or(0, |g| g.skipped())
    }

    fn snapshot(&mut self) -> Result<Arc<DocSnapshot>, IngestError> {
        if let Some(held) = &self.snapshot {
            return Ok(Arc::clone(held));
        }
        if let (Some(budget), None) = (&self.budget, &self.held) {
            let bytes = self.set.reserve_bytes();
            self.held = Some(
                budget
                    .try_reserve(Pool::RequestBodies, bytes)
                    // ALLOC: error path; one message.
                    .map_err(|e| {
                        IngestError::Rejected(format!("ingest pipelines could not be read: {e}"))
                    })?,
            );
        }
        // ALLOC: two buffers a request that names a pipeline, reserved first read.
        let mut marker = vec![0u8; self.set.marker_bytes()];
        // ALLOC: as above.
        let mut body = vec![0u8; self.set.body_bytes()];
        let read = self
            .set
            .docs
            .snapshot(&self.set.cache, &mut marker, &mut body)
            .map_err(|e: MetaError| {
                // ALLOC: error path; one message.
                IngestError::Unavailable(format!("ingest pipelines could not be read: {e}"))
            })?;
        self.snapshot = Some(Arc::clone(&read));
        Ok(read)
    }
}

impl Ingest for Run<'_> {
    fn run(&mut self, id: &str, source: &[u8]) -> Result<Vec<u8>, IngestError> {
        if self.pipelines.is_none() {
            let snapshot = self.snapshot()?;
            self.pipelines = Some(SnapshotPipelines::new(snapshot));
        }
        let Some(pipelines) = &self.pipelines else {
            return Err(IngestError::Missing);
        };
        match pipelines.get(id) {
            Some(Ok(pipeline)) => pipeline
                .run_in(
                    source,
                    self.geo.as_deref().map(|g| g as &dyn GeoLookup),
                    pipelines,
                    id,
                )
                .map_err(|reason| {
                    if reason == oss_coordinator::ingest::DROPPED {
                        IngestError::Dropped
                    } else {
                        IngestError::Failed(reason)
                    }
                }),
            Some(Err(reason)) => Err(IngestError::Failed(reason)),
            None => Err(IngestError::Missing),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_blob::Emulator;
    use oss_mem::{BudgetConfig, MemoryBudget, Pool};

    #[test]
    fn a_run_holds_the_request_pool_only_from_its_first_read_to_its_end() {
        let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
        let set = IngestPipelines::open(&store, "", 4096).expect("opens");
        let budget = MemoryBudget::new(
            &BudgetConfig::new(1 << 20)
                .with_pool(Pool::RequestBodies, 64 << 10)
                .expect("pool"),
        );
        let held = || budget.in_use(Pool::RequestBodies);
        let mut run = set.run_in(budget.clone());
        assert_eq!(held(), 0, "a run that has read nothing holds nothing");
        assert!(matches!(run.run("none", b"{}"), Err(IngestError::Missing)));
        assert_eq!(
            held(),
            set.reserve_bytes(),
            "the first read takes its two buffers"
        );
        assert!(matches!(run.run("again", b"{}"), Err(IngestError::Missing)));
        assert_eq!(held(), set.reserve_bytes(), "a later read takes no more");
        drop(run);
        assert_eq!(held(), 0, "the end of the request gives them back");
    }

    #[test]
    fn a_full_pool_fails_the_read_not_the_run() {
        let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
        let set = IngestPipelines::open(&store, "", 4096).expect("opens");
        let budget = MemoryBudget::new(
            &BudgetConfig::new(1 << 20)
                .with_pool(Pool::RequestBodies, 4096)
                .expect("pool"),
        );
        let mut run = set.run_in(budget);
        assert!(matches!(run.run("p", b"{}"), Err(IngestError::Rejected(_))));
    }
}
