//! `GET|POST /{index}/_search` on a reader: the REST handler over
//! `oss-reader`.
//!
//! Ported from `RestSearchAction.prepareRequest`
//! (server/src/main/java/org/opensearch/rest/action/search/RestSearchAction.java)
//! for the `size` and `from` parameters, and the index lookup's
//! `IndexNotFoundException` (server/src/main/java/org/opensearch/index/IndexNotFoundException.java),
//! at OpenSearch 3.10.0. The body streams into the reader's token recorder
//! a chunk at a time, charged to the request-body pool as it grows. An
//! index is opened on its first search, with two GETs, and kept open: this
//! node never polls the object store for an index, so it sees a newer
//! commit only once it is told of one. What an open index keeps in the heap
//! is charged to the `open_indexes` pool before it is opened; when the pool
//! is full the least recently searched index is closed
//! ([ADR 0014](../../../docs/adr/0014-open-indexes-pool.md)).

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use crate::open_indexes::{OpenSet, lock};
use lucene_store::page_cache::PageCache;
use oss_blob::{BlobStore, PooledStore};
use oss_mem::{MemoryBudget, Reservation};
use oss_reader::OpenShard;
use oss_reader::commit_push::{NewestSource, PushedCommits, Stage};
use oss_reader::dsl::DslError;
use oss_reader::failure::SearchError;
use oss_reader::overlay::OverlaySource;
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router};
pub use search_pipeline_run::{PipelineFault, PipelineSource};
pub use template::{TemplateFault, TemplateSource};

/// The descriptor-confirmed effort for a live index.
pub trait KnnEffortSource: Send + Sync {
    /// Returns the confirmed setting for `uuid`. An outer `None` means no
    /// snapshot was available. The inner `None` means the setting was unset.
    fn effort(
        &self,
        index: &str,
        uuid: &str,
        budget: &MemoryBudget,
    ) -> Result<Option<Option<usize>>, oss_mem::Exhausted>;
}

/// An open index and its charge to the `open_indexes` pool, released when
/// the last search holding it finishes.
pub(crate) struct Held<S: BlobStore + 'static> {
    pub(crate) shard: OpenShard<S>,
    /// The shard with an overlay on top, for the overlay it was made from.
    view: Mutex<Option<overlay::OverlayView<S>>>,
    /// What analyses the fields the index pins an analyzer for, held for as
    /// long as the index is open; none for an index that pins nothing.
    pub(crate) pinned: Option<Arc<dyn oss_reader::pinned::PinnedTokens>>,
    /// Where the commit it is open on sits among its writer's.
    pub(crate) stage: Stage,
    /// The index's name.
    pub(crate) index: String,
    /// Which shard of the index this is.
    pub(crate) shard_no: u32,
    charge: Reservation,
    /// Told when this engine lets go, so it can drop what it kept for it.
    source: Option<Arc<dyn OverlaySource>>,
    epoch: Instant,
    /// Opened on the empty commit of a shard whose first publish has not
    /// landed: with an overlay, a search of it is answered only under a
    /// tail the writer confirmed as complete.
    pub(crate) unpublished: bool,
    /// When, in milliseconds since the service started, the descriptor last allowed a read.
    pub(crate) checked: std::sync::atomic::AtomicU64,
}

/// Whether this node's writer holds shard `shard` of the index with this
/// UUID and has never published it.
pub type NeverPublished = Arc<dyn Fn(&str, u32) -> bool + Send + Sync>;

/// Serves searches of the indexes under one deployment base.
pub struct SearchService<S: BlobStore + 'static> {
    store: Arc<PooledStore<S>>,
    cache: Arc<PageCache>,
    base: String,
    node_id: String,
    budget: MemoryBudget,
    pub(crate) open: Mutex<OpenSet<Held<S>>>,
    /// Commits pushed for open indexes that fell behind, for the open that
    /// follows.
    pub(crate) pushed: Mutex<PushedCommits>,
    /// Index shapes read from descriptors, for planning a search whose
    /// shard 0 is not open.
    #[cfg(feature = "coordinator")]
    pub(crate) shapes: Mutex<plan::Shapes>,
    /// What pruning keeps between searches.
    #[cfg(feature = "coordinator")]
    prune_kept: Mutex<prune::Kept>,
    /// What the keep time of a pushed commit counts from.
    pub(crate) epoch: Instant,
    /// What asks a staging writer for its newest commit on a cold open.
    newest: OnceLock<Arc<dyn NewestSource>>,
    /// Where a search finds the overlay of the shard it serves; none, and a
    /// search is answered from the commit.
    overlay: OnceLock<Arc<dyn OverlaySource>>,
    /// Whether the shard a search serves holds what its writer answered as
    /// refreshed; none, and it is taken to.
    fresh: OnceLock<Arc<crate::tail_fresh::TailFresh>>,
    /// Which shards (index UUID, number) this node's own writer holds and
    /// has never published: such a shard opens as its empty commit with no
    /// overlay. Unset, only with an overlay.
    empty_unpublished: OnceLock<NeverPublished>,
    /// The layers a setting resolves through above an index's own.
    layers: OnceLock<open_prefetch::Layered>,
    /// Where a search of a point in time reads its view; none, and it is
    /// refused.
    pits: OnceLock<frozen::PitAccess>,
    /// The gate that orders searches under pressure, with what names a
    /// search's tenant and level; none, and every search runs at once.
    slots: OnceLock<crate::search_slots::Gated>,
    /// Where each search's time is noted for the warm copy's serve rate;
    /// none, and none is.
    pressure: OnceLock<Arc<crate::warm_pressure::Pressure>>,
    /// The slowest recent searches, for `GET /_insights/top_queries`.
    insights: insights::Insights,
    /// The searches running now, for `GET /_insights/live_queries`.
    live: Arc<insights_live::LiveTable>,
    /// The other nodes' insights, asked by the cluster-wide top queries;
    /// none, and the answer is this node's.
    insight_peers: OnceLock<Arc<dyn insights_peers::InsightPeers>>,
    /// Cluster-wide top queries answers being made now.
    insight_gathers: std::sync::atomic::AtomicUsize,
    /// Loads the modules an index pins; none, and such an index is refused.
    modules: OnceLock<Arc<dyn crate::search_modules::ModuleOpener>>,
    /// Where each open's files are copied to local disk; none, and none is.
    copies: OnceLock<Arc<crate::local_copy::LocalCopies>>,
    /// Where `?search_pipeline=` finds its pipelines; none, and naming one
    /// is refused.
    pipelines: OnceLock<(Arc<dyn PipelineSource>, Arc<std::sync::atomic::AtomicBool>)>,
    /// Where a stored template is found; none, and naming one is refused.
    templates: OnceLock<Arc<dyn TemplateSource>>,
    /// Where an alias's members are read; none, and an alias is no index.
    aliases: OnceLock<Arc<dyn alias::AliasSource>>,
    /// Where a request's document-level security filter comes from; none,
    /// and no read is narrowed.
    scope: OnceLock<Arc<dyn scope::ReadScope>>,
    /// What freezes an index for a scroll; none, and a scroll is refused.
    scroll: OnceLock<Arc<dyn scroll::ScrollViews>>,
    /// Where `terms` lookups read their documents; none, and one is refused.
    docs: OnceLock<Arc<dyn body::DocSource>>,
    knn_effort_source: OnceLock<Arc<dyn KnnEffortSource>>,
}

impl<S: BlobStore + 'static> SearchService<S> {
    /// A service reading `store` under `base`, through `cache`, reporting
    /// shard failures as node `node_id`, charging open indexes to
    /// `budget`'s `open_indexes` pool.
    pub fn new(
        store: Arc<PooledStore<S>>,
        cache: Arc<PageCache>,
        base: &str,
        node_id: &str,
        budget: &MemoryBudget,
    ) -> Self {
        Self {
            store,
            cache,
            // ALLOC: startup only.
            base: base.to_owned(),
            // ALLOC: startup only.
            node_id: node_id.to_owned(),
            budget: crate::painless_setting::installing_compile_cache(budget),
            open: Mutex::default(),
            pushed: Mutex::new(PushedCommits::new(4096, 4_194_304)),
            #[cfg(feature = "coordinator")]
            shapes: Mutex::default(),
            #[cfg(feature = "coordinator")]
            prune_kept: Mutex::default(),
            epoch: Instant::now(),
            newest: OnceLock::new(),
            overlay: OnceLock::new(),
            fresh: OnceLock::new(),
            empty_unpublished: OnceLock::new(),
            layers: OnceLock::new(),
            pits: OnceLock::new(),
            slots: OnceLock::new(),
            pressure: OnceLock::new(),
            insights: insights::Insights::new(),
            live: insights_live::LiveTable::new(),
            insight_peers: OnceLock::new(),
            insight_gathers: std::sync::atomic::AtomicUsize::new(0),
            modules: OnceLock::new(),
            copies: OnceLock::new(),
            pipelines: OnceLock::new(),
            templates: OnceLock::new(),
            aliases: OnceLock::new(),
            scope: OnceLock::new(),
            scroll: OnceLock::new(),
            docs: OnceLock::new(),
            knn_effort_source: OnceLock::new(),
        }
    }

    /// What the search gate has done so far; none when no gate is installed.
    #[must_use]
    pub fn search_slots_report(&self) -> Option<crate::search_slots::Report> {
        self.slots.get().map(|gated| gated.gate().report())
    }

    /// Installs the search gate. False when one is installed already.
    pub fn set_search_slots(&self, slots: crate::search_slots::Gated) -> bool {
        self.slots.set(slots).is_ok()
    }

    /// Installs where each search's time is noted. False when one is
    /// installed already.
    pub fn set_search_pressure(&self, pressure: Arc<crate::warm_pressure::Pressure>) -> bool {
        self.pressure.set(pressure).is_ok()
    }

    /// How many indexes are open.
    pub fn open_indexes(&self) -> usize {
        self.lock().len()
    }

    pub(crate) fn lock(&self) -> std::sync::MutexGuard<'_, OpenSet<Held<S>>> {
        lock(&self.open)
    }

    /// Installs the descriptor cache used by Lucene queries with no explicit effort.
    pub fn set_knn_effort_source(&self, source: Arc<dyn KnnEffortSource>) -> bool {
        self.knn_effort_source.set(source).is_ok()
    }

    fn index_effort(
        &self,
        index: &str,
        shard: &OpenShard<S>,
        source: &oss_reader::dsl::SearchSource,
        planned: Option<&oss_reader::IndexMeta>,
        live: bool,
    ) -> Result<oss_reader::knn::SearchEffort, oss_mem::Exhausted> {
        let meta = &shard.meta;
        if let Some(planned) = planned.filter(|planned| planned.uuid == meta.uuid) {
            return Ok(oss_reader::knn::index_effort(&planned.settings).into());
        }
        if live
            && let Some(cache) = self.knn_effort_source.get()
            && oss_reader::knn::needs_index_effort(source, &meta.mapping)
            && let Some(effort) = cache.effort(index, &meta.uuid, &self.budget)?
        {
            return Ok(effort.into());
        }
        Ok(oss_reader::knn::index_effort(&meta.settings).into())
    }

    /// Milliseconds since this service started: what a pushed commit's keep
    /// time counts.
    pub(crate) fn now_millis(&self) -> u64 {
        u64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

/// What a request gets instead of hits.
enum Answer {
    /// An error the HTTP edge answers, such as a full request-body pool.
    Rest(RestError),
    /// A search error body.
    Search(Box<SearchError>),
}

fn bad_request(e: DslError) -> Answer {
    // ALLOC: error path; one box.
    Answer::Search(Box::new(SearchError::request(e.status(), e.into_failure())))
}

fn send(resp: &mut Response<'_>, e: &SearchError) -> Result<(), RestError> {
    resp.send(e.status, JSON, &e.to_body())
}

/// The routes of a reader: `_search` on one index, by GET and POST.
pub fn routes<S: BlobStore + 'static>(
    router: Router,
    service: Arc<SearchService<S>>,
) -> Result<Router, RouteError> {
    let get = Arc::clone(&service);
    let any_get = Arc::clone(&service);
    let any_post = Arc::clone(&service);
    let counting = Arc::clone(&service);
    let caps = Arc::clone(&service);
    let multi = Arc::clone(&service);
    let analysis = Arc::clone(&service);
    let validating = Arc::clone(&service);
    let templating = Arc::clone(&service);
    let ranking = Arc::clone(&service);
    let scrolling = Arc::clone(&service);
    let insights = Arc::clone(&service);
    router
        .route(
            Method::Get,
            "/_search",
            SEARCH_PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| any_get.handle(req, resp),
        )?
        .route(
            Method::Post,
            "/_search",
            SEARCH_PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| any_post.handle(req, resp),
        )?
        .route(
            Method::Get,
            "/{index}/_search",
            SEARCH_PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| get.handle(req, resp),
        )?
        .route(
            Method::Post,
            "/{index}/_search",
            SEARCH_PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.handle(req, resp),
        )
        .and_then(|router| count::routes(router, counting))
        .and_then(|router| field_caps::routes(router, caps))
        .and_then(|router| msearch::routes(router, multi))
        .and_then(|router| analyze::routes(router, analysis))
        .and_then(|router| validate::routes(router, validating))
        .and_then(|router| template::routes(router, templating))
        .and_then(|router| rank_eval::routes(router, ranking))
        .and_then(|router| scroll::routes(router, scrolling))
        .and_then(|router| insights_route::routes(router, insights))
}

#[path = "search_handle.rs"]
mod handle;
#[path = "search_render.rs"]
mod render;

#[path = "search_alias.rs"]
pub mod alias;
#[path = "search_analyze.rs"]
mod analyze;
#[path = "search_body.rs"]
mod body;
#[path = "search_count.rs"]
mod count;
#[path = "search_explain.rs"]
mod explain;
#[path = "search_field_caps.rs"]
mod field_caps;
#[path = "search_frozen.rs"]
mod frozen;
#[path = "search_index_options.rs"]
mod index_options;
#[path = "search_knn.rs"]
pub mod knn_api;
#[path = "search_local_copy.rs"]
mod local_copy;
#[path = "search_msearch.rs"]
mod msearch;
#[path = "search_multi.rs"]
mod multi;
#[path = "search_older_commit.rs"]
mod older_commit;
#[path = "search_open.rs"]
pub(crate) mod open_shard;
#[path = "search_rank_eval.rs"]
mod rank_eval;
#[path = "search_scope.rs"]
pub mod scope;
#[path = "search_scroll.rs"]
mod scroll;
pub use scroll::ScrollViews;
#[path = "search_scroll_id.rs"]
mod scroll_id;
#[path = "search_scroll_request.rs"]
mod scroll_request;
#[path = "search_shard.rs"]
mod shard_query;
#[cfg(feature = "writer")]
#[path = "search_sql.rs"]
mod sql;
#[path = "search_template.rs"]
mod template;
#[path = "search_uri_query.rs"]
pub(crate) mod uri_query;
pub use body::DocSource;
use body::{read_source, record_body};
pub(crate) use open_shard::lock_pushed;
use uri_query::SEARCH_PARAMS;
#[path = "search_validate.rs"]
mod validate;
#[cfg(all(feature = "reader", feature = "writer"))]
#[path = "search_warm.rs"]
mod warm;
#[cfg(all(feature = "reader", feature = "writer"))]
#[path = "search_window.rs"]
mod window;
pub use shard_query::ShardQuery;
#[cfg(feature = "coordinator")]
#[path = "search_cold_cap.rs"]
pub mod cold_cap;
#[cfg(feature = "coordinator")]
#[path = "coordinate.rs"]
mod coordinate;
#[cfg(feature = "coordinator")]
#[path = "search_fanout.rs"]
pub mod fanout_cap;
#[path = "insights.rs"]
pub mod insights;
#[path = "insights_cluster.rs"]
mod insights_cluster;
#[cfg(feature = "writer")]
#[path = "insights_forward.rs"]
pub mod insights_forward;
#[path = "insights_live.rs"]
pub mod insights_live;
#[path = "insights_merge.rs"]
pub mod insights_merge;
#[path = "insights_peers.rs"]
pub mod insights_peers;
#[path = "insights_route.rs"]
mod insights_route;
#[path = "insights_setting.rs"]
pub mod insights_setting;
#[cfg(feature = "coordinator")]
#[path = "search_plan.rs"]
mod plan;
#[path = "search_profile.rs"]
mod profile;
#[cfg(feature = "coordinator")]
#[path = "search_prune.rs"]
pub mod prune;
#[path = "search_recheck.rs"]
pub mod recheck;
#[cfg(feature = "coordinator")]
pub use {coordinate::ShardError, plan::LayoutSource};
#[path = "open_prefetch.rs"]
pub mod open_prefetch;
#[path = "search_stop.rs"]
pub mod stop;
pub use stop::Stop;
use stop::cancelled;
#[path = "search_overlay.rs"]
mod overlay;
#[path = "search_pipeline_run.rs"]
mod search_pipeline_run;
#[path = "search_sample.rs"]
mod search_sample;

#[cfg(test)]
#[path = "search_tests.rs"]
mod tests;
#[cfg(all(test, feature = "reader", feature = "writer"))]
#[path = "search_warm_tests.rs"]
mod warm_tests;

mod start_error;
pub use start_error::StartError;
#[path = "search_start.rs"]
mod start;
pub use start::start_reader;
