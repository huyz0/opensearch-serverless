//! Search on the stock copies held here, primary or replica: the query and
//! the rows of its hits run by the shared search code over the copy's last
//! refreshed reader, with the index's mapping, analyzers and settings from
//! the applied state.
//!
//! A refresh here is a Lucene commit, and the engine opens its reader on
//! each one, so the search takes that reader (its segments shared, nothing
//! read again) and keeps it with the index's metadata until the next
//! refresh or a change of the index's mapping or settings. A search of a
//! copy whose last refresh is older than `index.refresh_interval` refreshes
//! it first, as a search-idle Java shard does; at `-1` it never does.

use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use lucene_analysis::Analyzer;
use lucene_search::reader::CacheKey;
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_reader::custom_analysis::Defined;
use oss_reader::dsl::SearchSource;
use oss_reader::failure::{Failure, SearchError};
use oss_reader::kind::{IndexInfo, SearchShard, ShardKind, apply_query_cache};
use oss_reader::search::{hits_bytes_at_effort, search_at_effort};
use oss_reader::shared_mapping::SharedMapping;
use oss_stock_cluster_state::SettingValue;
use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_stock_engine::engine::EngineError;
use oss_stock_wire::shard::ShardId;
use oss_transport::exception::RemoteException;
use oss_types::settings::Source;

use super::super::catalog::mapping::json_of;
use super::super::data_plane::{search_answer, time_value};
use super::super::placement::UUID;
use super::super::shard_actions::{SearchAsk, Searched, refuse};
use super::shards::{StockShards, lock};
use crate::search_shard_action::Found;

/// Stock's refresh interval setting, and its default.
const REFRESH_INTERVAL: &str = "index.refresh_interval";
const DEFAULT_REFRESH: Duration = Duration::from_secs(1);

/// A copy's files, read into its reader when it opened: a search reads
/// nothing through a directory.
pub(crate) struct LocalFiles;

/// A stock copy held on this member's disk.
pub(crate) struct Stock;

impl ShardKind for Stock {
    type Directory = LocalFiles;
    type Meta = StockMeta;

    fn stages_disk_hnsw(_: &LocalFiles) -> bool {
        false
    }
}

/// What a search reads of a stock index, from the applied state.
#[derive(Clone)]
pub(crate) struct StockMeta {
    uuid: String,
    mapping: Arc<SharedMapping>,
    analysis: Defined,
    /// The index's settings with one value, by key; a list reads as unset.
    settings: BTreeMap<String, String>,
}

impl IndexInfo for StockMeta {
    fn uuid(&self) -> &str {
        &self.uuid
    }

    fn mapping(&self) -> &Arc<SharedMapping> {
        &self.mapping
    }

    fn analysis(&self) -> &Defined {
        &self.analysis
    }

    fn settings(&self) -> &dyn Source {
        &self.settings
    }
}

/// The metadata a search reads of `index`.
///
/// # Errors
///
/// A mapping or analysis settings that do not read, named.
pub(super) fn meta_of(index: &IndexMetadata) -> Result<StockMeta, String> {
    // ALLOC: one entry a setting of the index, once a mapping or settings
    // version of a searched copy.
    let mut settings = BTreeMap::new();
    let mut json = serde_json::Map::new();
    for (key, value) in index.settings.0.iter() {
        match value {
            SettingValue::Null => {}
            SettingValue::String(s) => {
                settings.insert(key.clone(), s.clone());
                json.insert(key.clone(), serde_json::Value::String(s.clone()));
            }
            SettingValue::List(items) => {
                let items = items.iter().cloned().map(serde_json::Value::String);
                json.insert(key.clone(), serde_json::Value::Array(items.collect()));
            }
        }
    }
    let json = serde_json::to_vec(&json).map_err(|e| format!("index settings: {e}"))?;
    let analysis = Defined::of(Some(&json)).map_err(|e| e.0)?;
    // The analyzers and normalizers the index defines are named by its
    // fields, so the mapping reads with them, as a serverless index's does.
    let pins: Vec<String> = analysis
        .registry()
        .into_iter()
        .flat_map(|r| {
            r.names().map(str::to_owned).chain(
                r.normalizer_names()
                    .map(|n| format!("{}{n}", oss_doc::mapping::analyzers::NORMALIZER_PREFIX)),
            )
        })
        .collect();
    // A stock index builds vector graphs only at `index.knn: true`; unset,
    // the k-NN plugin searches its vectors exactly.
    let exact_knn = settings.get("index.knn").map(|v| v.trim()) != Some("true");
    let mapping = SharedMapping::parse(&json_of(index)?, &pins, exact_knn)
        .map_err(|e| format!("mapping: {}", e.0))?;
    Ok(StockMeta {
        uuid: settings.get(UUID).cloned().unwrap_or_default(),
        mapping: Arc::new(mapping),
        analysis,
        settings,
    })
}

/// A copy's reader and metadata as last searched, kept until either moves.
pub(crate) struct View {
    /// The engine's reader the view shares segments with.
    reader: CacheKey,
    /// The index's mapping and settings versions the metadata is of.
    versions: (i64, i64),
    shard: Arc<SearchShard<Stock>>,
}

/// When the copy was last refreshed for a search.
pub(crate) type Refreshed = Option<Instant>;

/// The query pool a member holding stock shards searches in when none is
/// set: the share of the default memory a member's query pool takes.
pub(super) const QUERY_BYTES: usize = (1 << 30) / 100 * 15;

/// A budget of one query pool of `bytes`.
pub(super) fn query_budget(bytes: usize) -> MemoryBudget {
    let config = BudgetConfig::new(bytes)
        .with_pool(Pool::QueryExecution, bytes)
        .unwrap_or_else(|_| BudgetConfig::new(0));
    MemoryBudget::new(&config)
}

impl StockShards {
    /// These copies, a search's hits held in a query pool of `bytes`.
    #[must_use]
    pub(crate) fn searching(self, bytes: usize) -> Self {
        self.share_budget(query_budget(bytes));
        self
    }

    /// Holds a search's hits in `budget`'s query pool: the node's, once a
    /// member serving a storage mode built one, so the two engines' searches
    /// share one pool.
    pub(crate) fn share_budget(&self, budget: MemoryBudget) {
        *self.budget.write().unwrap_or_else(PoisonError::into_inner) = budget;
    }

    /// Runs `ask` on the copy of its shard held here.
    pub(super) fn search_copy(
        &self,
        ask: &SearchAsk<'_>,
    ) -> Result<Arc<dyn Searched>, RemoteException> {
        let view = self.view(ask.shard)?;
        let index = ask.shard.index.name.as_str();
        let budget = self
            .budget
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        search_answer(&budget, ask, |source, grow| {
            found(&view, index, source, grow)
        })
    }

    /// The view a search of `shard` reads: the copy's last refreshed
    /// reader, refreshed first when its interval passed, and the index's
    /// metadata in the applied state. An engine that fails, or failed
    /// before, shuts the copy as any request it fails does.
    pub(super) fn view(&self, shard: &ShardId) -> Result<Arc<SearchShard<Stock>>, RemoteException> {
        let not_held = || refuse::not_held(shard);
        let slot = self.slot(shard).ok_or_else(not_held)?;
        let state = self.recoveries.committed.get().ok_or_else(not_held)?;
        let metadata = state
            .metadata
            .indices
            .get(&shard.index.name)
            .filter(|m| m.settings.get(UUID) == Some(shard.index.uuid.as_str()))
            .ok_or_else(not_held)?;
        let versions = (metadata.mapping_version, metadata.settings_version);
        let every = refresh_every(metadata.settings.get(REFRESH_INTERVAL));
        let due =
            every.is_some_and(|every| lock(&slot).refreshed.is_none_or(|at| at.elapsed() >= every));
        let key = self.run(shard, &slot, |engine, _| {
            if let Some(reason) = engine.failure() {
                // ALLOC: error path; the reason, once a refused search.
                return Err(EngineError::Failed(reason.to_owned()));
            }
            if due {
                engine.refresh()?;
            }
            Ok(engine
                .shard()
                .last_reader()
                .map(|reader| reader.reader_cache_helper().key()))
        })?;
        let mut held = lock(&slot);
        if due {
            held.refreshed = Some(Instant::now());
        }
        let key = key
            .ok_or_else(|| refuse::illegal_state("the copy has no commit to search".to_owned()))?;
        if let Some(view) = &held.view
            && view.reader == key
            && view.versions == versions
        {
            return Ok(Arc::clone(&view.shard));
        }
        // The engine's reader now, which a write between the two locks may
        // have moved past `key`: the view keeps the one it copies.
        let taken = held
            .with(|s| {
                s.shard().last_reader().map(|reader| {
                    (
                        reader.reader_cache_helper().key(),
                        // ALLOC: one handle a segment, once a refresh of a
                        // searched copy; the segments are shared.
                        reader.with_readers_appended(Vec::new()),
                    )
                })
            })
            .flatten()
            .ok_or_else(not_held)?;
        let reader = taken
            .1
            .map_err(|e| refuse::illegal_state(format!("the copy's reader: {e}")))?;
        let meta = meta_of(metadata).map_err(refuse::illegal_state)?;
        apply_query_cache(&reader, &meta);
        let searched = Arc::new(SearchShard {
            directory: Arc::new(LocalFiles),
            reader,
            meta,
            shard: u32::try_from(shard.id).map_err(|_| not_held())?,
        });
        held.view = Some(View {
            reader: taken.0,
            versions,
            shard: Arc::clone(&searched),
        });
        Ok(searched)
    }
}

/// How often a search refreshes a copy: the index's
/// `index.refresh_interval`, one second when unset or unreadable, and
/// never at `-1`.
fn refresh_every(set: Option<&str>) -> Option<Duration> {
    match set.map(str::trim) {
        Some("-1") => None,
        Some(text) => Some(time_value(text).unwrap_or(DEFAULT_REFRESH)),
        None => Some(DEFAULT_REFRESH),
    }
}

/// Runs `source` on `shard` of `index`: its hits, their rows and sort
/// values, the bytes they read into asked of `grow` first.
fn found(
    shard: &SearchShard<Stock>,
    index: &str,
    source: &SearchSource,
    grow: &dyn Fn(usize) -> io::Result<()>,
) -> Result<Found, Box<SearchError>> {
    let failure = |status: u16, kind: &'static str, e: &dyn std::fmt::Display| {
        // ALLOC: error path; one box and the reason.
        Box::new(SearchError::request(
            status,
            Failure::plain(kind, e.to_string()),
        ))
    };
    let effort = oss_reader::knn::index_effort(shard.meta.settings()).into();
    grow(hits_bytes_at_effort(source, shard, effort))
        .map_err(|e| failure(429, "circuit_breaking_exception", &e))?;
    let analyzer = Analyzer::standard(None);
    let mut hits = search_at_effort(shard, index, source, &analyzer, None, effort)
        .map_err(|e| Box::new(SearchError::request(e.status, e.failure)))?;
    let shapes = if source.sort.is_empty() {
        None
    } else {
        oss_reader::search_sort_shape::shapes(&source.sort, shard, index)
            .map_err(|e| Box::new(SearchError::request(e.status, e.failure)))?
    };
    let rows = oss_reader::response::fetch_rows(shard, &hits, &mut |n| grow(n))
        .map_err(|e| failure(503, "search_phase_execution_exception", &e))?;
    // The hits' values move out: the rows are already read.
    let sort = if shapes.is_some() {
        // ALLOC: one entry a hit of a sorted search, at most the window.
        hits.hits
            .iter_mut()
            .map(|h| std::mem::take(&mut h.sort))
            .collect()
    } else {
        Vec::new()
    };
    Ok(Found {
        total: hits.total,
        exact: hits.exact,
        max_score: hits.max_score,
        terminated_early: hits.terminated_early,
        rows,
        aggregations: hits.aggregations,
        sort,
        shapes,
    })
}

#[cfg(test)]
#[path = "search_tests.rs"]
mod tests;
