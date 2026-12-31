//! The composition root of a node with the reader and writer roles: their
//! services and routes on one router, and the timers, over one shared store.

use std::net::TcpListener;
use std::sync::Arc;

use oss_blob::{BlobStore, Shared};
use oss_mem::{BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_meta::PitClock;
use oss_rest::{Router, Server, ServerConfig};
use oss_writer::bulk::BulkBudget;

use crate::assemble_reader_store::{STORE_BUFFERS, reader_store};
use crate::bulk_route::{self, BulkService};
use crate::clock::now_millis;
use crate::doc_route;
use crate::get_route::{self, GetService};
use crate::handlers::Registry;
#[cfg(feature = "coordinator")]
use crate::index_delete;
#[cfg(feature = "coordinator")]
use crate::index_route;
use crate::pit_route::{self, PitService};
use crate::refresh_route::{self, RefreshService};
use crate::search::{self, SearchService};
use crate::tail_node::{self, TailError, TailNode, TailParts};
use crate::update_route::{self, UpdateService};
use crate::writer::{JanitorTimer, PublishTimer, WriterRole};

pub use crate::assemble_config::{Config, StockIdentityFiles};
pub use crate::assemble_error::AssembleError;
pub use crate::assemble_running::Running;
pub use crate::assemble_writer::{Drain, Writer};

/// A node built and not yet listening.
pub struct Assembled {
    pub(crate) router: Router,
    cat_help: Arc<crate::cat_help::Help>,
    /// The search service every `_search` goes through.
    pub search: Arc<SearchService<Shared>>,
    /// The role the write routes write through.
    pub role: Arc<WriterRole>,
    /// Asynchronous search when on: answers its routes and relayed calls.
    pub async_search: Option<Arc<crate::async_search::Service>>,
    /// The bulk service a background writer indexes documents through.
    pub(crate) bulk: Arc<BulkService>,
    pub(crate) cluster_health: Arc<crate::alerting_route::ClusterHealth>,
    timer: PublishTimer,
    janitor: JanitorTimer,
    drain: Drain,
    /// The tasks of background by-query and reindex requests.
    #[cfg(feature = "coordinator")]
    pub tasks: Arc<crate::by_query::Tasks>,
    tail: Option<TailNode>,
    pub(crate) budget: MemoryBudget,
    pub(crate) get_hedge: Arc<oss_blob::GetHedge>,
    /// What the page cache's records are charged, held for the node's life.
    cache_records: Option<oss_mem::Reservation>,
    pub(crate) search_queue: Option<Arc<crate::search_queue::QueueAdmission>>,
    /// Where lifecycle events go, for the plugins that subscribe.
    pub(crate) events: crate::lifecycle_bus::Bus,
    /// The settings the loaded plugins declare, and what each was told.
    pub(crate) plugin_settings: Arc<crate::plugin_gates::settings::PluginSettings>,
    /// The sender alerting and ISM post through; none when notifications are off.
    pub notifier: Option<Arc<crate::notifications_route::Notifier>>,
    /// What the index state management runner's actions run through.
    #[cfg(feature = "coordinator")]
    pub(crate) ism_backend: Arc<crate::ism_run::node_backend::NodeBackend>,
    /// The datasource service, whose refresh tick the job loop can adopt.
    #[cfg(feature = "coordinator")]
    pub(crate) ip2geo: Arc<crate::ip2geo_route::Ip2Geo>,
    /// The jobs plugins registered, for the loops that run them.
    #[cfg(feature = "coordinator")]
    pub(crate) schedules: Arc<crate::plugins::PluginSchedules>,
    /// The repair of lost holders, once a holder starts it: for node stats.
    pub(crate) repair: Arc<std::sync::OnceLock<Arc<crate::ebs_repair::Repair>>>,
    /// The per-node GC's stats, once a holder starts it: for node stats.
    pub(crate) gc: Arc<std::sync::OnceLock<GcStatsJson>>,
    /// The holder's answers and copies, once a holder starts: for node stats.
    pub(crate) holder: Arc<std::sync::OnceLock<HolderStatsJson>>,
    /// The quorum log replica's slot, once boot registers it: for node stats.
    pub(crate) quorum_log: Arc<std::sync::OnceLock<Arc<crate::quorum_replica::ReplicaSlot>>>,
    /// The node's cost counters, once boot makes them: for node stats.
    pub(crate) cost: Arc<std::sync::OnceLock<Arc<crate::cost_stats::CostParts>>>,
    /// The state role's admin, once boot starts the role: for its routes.
    #[cfg(all(feature = "reader", feature = "writer"))]
    pub(crate) state_admin: crate::state_admin_route::AdminSlot,
    /// Where boot puts the closer of a gone node's quorum log epochs.
    #[cfg(all(feature = "reader", feature = "writer"))]
    pub(crate) quorum_force: crate::quorum_peer::force::ForceSlot,
    /// The source a snapshot take of an `ebs` index reads, once boot sets it.
    pub(crate) snapshot_peers: crate::snapshot_ebs::SnapshotPeers,
    /// Where the node's metadata registers live, as assembly was given it.
    pub(crate) registers: crate::meta_registers::MetaRegisters,
}

/// Draws the per-node GC's stats as JSON.
pub(crate) type GcStatsJson = Box<dyn Fn() -> String + Send + Sync>;

/// Draws the holder's stats object; `None` until it answered anything.
pub(crate) type HolderStatsJson = Box<dyn Fn() -> Option<String> + Send + Sync>;

impl Assembled {
    /// The router this node serves, for a listing of its routes.
    #[must_use]
    pub fn router(&self) -> &oss_rest::Router {
        &self.router
    }

    /// The backend the index state management runner's actions run through,
    /// which calls this node's own routes once the node has started.
    #[cfg(feature = "coordinator")]
    #[must_use]
    pub fn ism_backend(&self) -> Arc<crate::ism_run::node_backend::NodeBackend> {
        Arc::clone(&self.ism_backend)
    }

    /// Turns the tail overlay on when `parts` say so, and gives the
    /// transport handlers for it; `None` when it is off or already on.
    ///
    /// # Errors
    ///
    /// [`TailError`] when a tail action is registered twice.
    pub fn wire_tail(&mut self, parts: TailParts) -> Result<Option<Registry>, TailError> {
        if self.tail.is_some() {
            return Ok(None);
        }
        let wired = tail_node::wire(&self.search, &self.role, self.budget.clone(), parts)?;
        Ok(wired.map(|(node, registry)| {
            self.tail = Some(node);
            registry
        }))
    }

    /// Changes this node's refresh visibility; `None` while the tail is off.
    pub fn tail_visibility(&self) -> Option<tail_node::VisibilityHandle> {
        self.tail.as_ref().map(|t| t.visibility.clone())
    }

    /// Starts serving on `listener`, the server's buffers charged to `budget`.
    ///
    /// # Errors
    ///
    /// [`AssembleError::Server`] when the server does not start; `Security` for a taken JWT parameter.
    pub fn start(
        self,
        listener: TcpListener,
        config: ServerConfig,
        budget: &MemoryBudget,
    ) -> Result<Running, AssembleError> {
        crate::security_proxy::free_token_param(&self.router).map_err(AssembleError::Security)?;
        self.cat_help.capture(&self.router);
        let server =
            Server::start(listener, config, self.router, budget).map_err(AssembleError::Server)?;
        // The runner's route calls need the running server.
        #[cfg(feature = "coordinator")]
        self.ism_backend
            .attach(server.local(crate::ism_run::node_backend::LOCAL_ROUTES));
        Ok(Running {
            server,
            search: self.search,
            role: self.role,
            _timer: self.timer,
            _janitor: self.janitor,
            _drain: self.drain,
            tail: self.tail,
            _cache_records: self.cache_records,
        })
    }
}

/// Builds a node's services over `store` and registers their routes.
///
/// # Errors
///
/// An [`AssembleError`] when the budget cannot hold the node, a store
/// refuses the base, or a route is registered twice.
pub fn assemble(
    config: &Config,
    store: Arc<dyn BlobStore>,
    budget: &MemoryBudget,
    writer: Writer,
) -> Result<Assembled, AssembleError> {
    if budget.limit(Pool::OpenIndexes) == 0 {
        return Err(AssembleError::NoOpenIndexes);
    }
    let buffers = BufferPool::new(budget, Pool::Transport, SMALL_BUFFER, STORE_BUFFERS)
        .map_err(|e| AssembleError::Memory(format!("{e:?}")))?;
    let (reader, get_hedge) = reader_store(&store, budget);
    let (reader, copies) =
        crate::assemble_reader_store::local_copies(config, &store, reader, budget)?;
    let pooled = Arc::new(
        (config.registers.pooled(Shared::new(reader), buffers)).with_wait(config.store_buffer_wait),
    );
    let (cache, cache_records) = crate::page_cache_disk::build(config, budget)?;
    // ALLOC: startup only.
    let search = Arc::new(SearchService::new(
        pooled,
        cache,
        &config.base,
        &config.node_id,
        budget,
    ));
    if let Some(copies) = copies {
        search.set_local_copies(copies);
    }
    crate::search_modules::install(&search, &store, &config.base, budget);
    crate::search::alias::install(&search, &store, config).map_err(AssembleError::Store)?;
    #[cfg(feature = "coordinator")]
    let bucket_wiring = writer.buckets.clone();
    let role = crate::assemble_writer::role(config, &store, budget, writer);
    let clock: PitClock = Arc::new(now_millis);
    let new_pits = || {
        (config
            .registers
            .pits(Arc::clone(&store), &config.base, Arc::clone(&clock)))
        .map_err(|e| AssembleError::Store(e.to_string()))
    };
    role.set_mapping_growth(&store, config)?;
    let (pits, janitor_pits, search_pits) = (new_pits()?, new_pits()?, new_pits()?);
    search.set_point_in_time(search_pits, Arc::clone(&clock), config.pit_buffer_bytes);
    crate::admin_assemble::search_pipelines(config, &store, &search)?;
    crate::admin_assemble::stored_templates(config, &store, &search)?;
    let descriptors = config
        .registers
        .descriptors(Arc::clone(&store), &config.base, config.delete_mode)
        .map_err(|e| AssembleError::Store(e.to_string()))?;
    let pit = Arc::new(PitService::new(
        pits,
        descriptors,
        Arc::clone(&clock),
        config.pit_buffer_bytes,
    ));
    search.set_scroll_views(Arc::clone(&pit) as _);
    let closing = Arc::clone(&search);
    pit.set_release_hook(Arc::new(move |id| {
        closing.close_view(id);
    }));
    let ingest = crate::admin_assemble::ingest_pipelines(config, &store)?;
    let script_source = crate::admin_assemble::script_source(&store, config, budget)?;
    let bulk = Arc::new(
        BulkService::new(
            Arc::clone(&role),
            BulkBudget::new(config.bulk_bytes, config.bulk_holders),
            config.bulk,
            config.address,
        )
        .with_ingest(ingest.clone())
        .with_scripts(Arc::clone(&script_source) as _)
        .with_audit(config.write_audit.clone())
        .with_auto_create(Arc::clone(&config.live.auto_create)),
    );
    let docs = doc_route::assembled(&role, config, ingest);
    let router =
        search::routes(Router::new(), Arc::clone(&search)).map_err(AssembleError::Route)?;
    let router = search::knn_api::routes(router.gated(Some(Arc::clone(&config.live.knn))), &search)
        .map_err(AssembleError::Route)?
        .gated(None);
    let router = bulk_route::routes(router, Arc::clone(&bulk)).map_err(AssembleError::Route)?;
    let router = doc_route::routes(router, docs).map_err(AssembleError::Route)?;
    let gets = Arc::new(GetService::new(Arc::clone(&role)));
    search.set_doc_source(Arc::clone(&gets) as _);
    gets.set_published(Arc::clone(&search) as _);
    let router = get_route::routes(router, Arc::clone(&gets)).map_err(AssembleError::Route)?;
    let updates = UpdateService::assembled(&role, config, Arc::clone(&script_source) as _);
    let router = update_route::routes(router, updates).map_err(AssembleError::Route)?;
    let refresh = RefreshService::for_deployment(config, &store, &role)?;
    let router = refresh_route::routes(router, refresh)
        .and_then(|r| {
            crate::maintenance_route::routes(
                r,
                Arc::new(crate::maintenance_route::MaintenanceService::new(
                    Arc::clone(&role),
                )),
            )
        })
        .map_err(AssembleError::Route)?;
    let router = pit_route::routes(router, pit).map_err(AssembleError::Route)?;
    let router = crate::usage_metrics::trace_route::routes(router).map_err(AssembleError::Route)?;
    let router = crate::resolve_route::mount(router, &store, config)?;
    let router = crate::split_route::mount(router, config, &store, &role)?;
    #[cfg(all(feature = "reader", feature = "writer"))]
    let (router, state_admin_slot) =
        crate::state_admin_route::mount(router).map_err(AssembleError::Route)?;
    #[cfg(all(feature = "reader", feature = "writer"))]
    let (router, quorum_force_slot) =
        crate::quorum_peer::force::mount(router).map_err(AssembleError::Route)?;
    let knn_models = crate::knn_model_cache::wire(config, &store, budget, &role);
    let plugin_settings = Arc::new(crate::plugin_gates::settings::PluginSettings::default());
    let (router, security) = crate::admin_assemble::register(
        router,
        &store,
        config,
        budget,
        &script_source,
        knn_models.as_ref(),
        &plugin_settings,
    )?;
    if let Some(security) = &security {
        security.audit.attach_sink(Arc::clone(&bulk) as _);
    }
    let sec = get_route::security::install(&gets, security)?;
    if let Some(state) = &sec {
        crate::doc_route::auto_create_gate::bind(&config.live, state);
        search.set_read_scope(Arc::new(
            crate::security_scope::SecurityScope::new(Arc::clone(state)).with_system(
                crate::security_authz::SystemGuard::live(Arc::clone(&config.live.system_indices)),
            ),
        ));
    }
    let router = crate::admin_assemble::ad_routes(router, config, &store, &search)?;
    let router = crate::knn_train_route::mount_training(
        router,
        &store,
        config,
        budget,
        Arc::clone(&search) as _,
    )?;
    let (router, slot) = crate::admin_assemble::alerting(router, config, &store, &search)?;
    let (router, notifier) = crate::notifications_assemble::mount(router, config, &store, budget)?;
    let router = crate::sql_route::mount(router, config, &search, &store, sec.as_ref())?;
    // A plugin's search is judged as its caller, on indexes granted whole.
    let plugin_search_guard = crate::plugins::WholeIndexGuard::for_node(sec.as_ref());
    let (router, async_search) =
        crate::async_search::mount(router, config, budget, Arc::clone(&search) as _)?;
    let bus = crate::lifecycle_bus::Bus::default();
    #[cfg(feature = "coordinator")]
    let (router, drain, tasks, ism_backend, ip2geo) = {
        use crate::index_assemble::{
            alias_routes, delete_service, index_service, pin_policy, restore_routes,
            settings_routes, stream_routes,
        };
        let pins = pin_policy(config, &store, budget, sec)?;
        let indices = index_service(config, &store, &clock, bucket_wiring.as_ref(), pins, &bus)?;
        let (router, aliases) = alias_routes(router, config, &store, &clock, &role)?;
        let deletes = delete_service(&role, config, &store, &clock, bucket_wiring.as_ref(), &bus)?;
        let (router, restores) = restore_routes(router, config, &store, &clock, &deletes, budget)?;
        let drain = index_delete::DrainTimer::spawn_gated(
            Arc::clone(&deletes),
            config.reclaim_every,
            config.reclaim_gate.clone(),
        )
        .with_restores(restores);
        let with = (&role, &indices, &deletes, budget);
        let (router, settings) = settings_routes(router, config, &store, with)?;
        let local = (&indices, &settings, &deletes, budget);
        let router = crate::plugin_proxy::divert::assembled(router, &store, config, local)?;
        let ism_backend = Arc::new(crate::ism_run::node_backend::NodeBackend::new(
            settings,
            Arc::clone(&deletes),
            aliases,
            notifier.clone(),
        ));
        let router = stream_routes(router, config, &store, &clock, &indices, &deletes, &search)?;
        let uploads = Arc::new(crate::geojson_upload::GeoUpload::new(
            Arc::clone(&bulk),
            Arc::clone(&indices),
            &config.node_id,
        ));
        let router =
            crate::geojson_upload::routes(router, uploads).map_err(AssembleError::Route)?;
        let (router, ip2geo) = crate::ip2geo_route::mount(router, &store, config)?;
        let router = crate::ml_route::mount(
            router,
            &store,
            config,
            budget,
            Arc::clone(&search) as _,
            (Arc::clone(&bulk), Some(Arc::clone(&indices))),
        )?;
        #[cfg(feature = "writer")]
        let router = crate::security_tenant::hook::install(router, config, &indices);
        let router = index_route::routes(router, indices).map_err(AssembleError::Route)?;
        let router = index_delete::routes(router, deletes).map_err(AssembleError::Route)?;
        let tasks = Arc::new(crate::by_query::Tasks::new(
            &config.node_id,
            budget,
            crate::by_query::now_millis(),
        ));
        let by_query = Arc::new(
            crate::by_query::ByQueryService::new(
                Arc::clone(&role),
                Arc::new(crate::by_query::SearchMatches::new(Arc::clone(&search))),
                BulkBudget::new(config.bulk_bytes, config.bulk_holders),
                config.address,
                Arc::clone(&tasks),
            )
            .with_scripts(Arc::clone(&script_source) as _)
            .with_reindex_settings(crate::by_query::reindex_settings::following(&search)),
        );
        let router = crate::by_query::routes(router, by_query).map_err(AssembleError::Route)?;
        (router, Some(drain), tasks, ism_backend, ip2geo)
    };
    #[cfg(not(feature = "coordinator"))]
    let drain: Option<()> = None;
    #[cfg(not(feature = "coordinator"))]
    let router = crate::ml_route::mount(
        router,
        &store,
        config,
        budget,
        Arc::clone(&search) as _,
        (Arc::clone(&bulk), None),
    )?;
    let modules = crate::plugins::configured_modules(
        &config.plugin_policy,
        &*store,
        &config.base,
        budget,
        config.plugins_grpc,
        config.plugins_native,
        config.plugins_native_stuck,
    );
    // The plugins' own job registry, reserved from the plugin pool.
    let plugin_jobs = Arc::new(crate::plugins::PluginJobs::for_node(
        &config.node_id,
        budget,
        Arc::clone(&search) as _,
    ));
    #[cfg(all(feature = "writer", feature = "coordinator"))]
    crate::jobs::list_as_tasks(plugin_jobs.jobs(), async_search.as_ref(), &tasks);
    let state = Arc::new(crate::plugins::StateBackend::new(
        Arc::clone(&store),
        &config.base,
        budget,
        Arc::new(oss_ext::host::NoBackend),
    ));
    let schedules = crate::plugins::PluginSchedules::for_node(&store, &config.base, &bus);
    let (router, cat_help) = crate::cat_help::reserve(router).map_err(AssembleError::Route)?;
    let router = crate::plugins::install_configured(
        router,
        &config.plugin_policy,
        &bulk,
        crate::plugins::HostSinks {
            jobs: plugin_jobs,
            schedules: Arc::clone(&schedules) as _,
            search: Arc::new(crate::plugins::NodeSearch::new(
                Arc::clone(&search) as _,
                plugin_search_guard,
            )),
            egress: Arc::new(crate::plugins::NodeEgress::new(Arc::new(
                crate::notifications_route::Deliverer::new(
                    crate::notifications_route::system_lookup(),
                    crate::notifications_route::EgressPolicy::from_env(),
                    crate::notifications_route::Limits::default(),
                ),
            ))),
            behind: state,
        },
        &bus,
        &modules,
        (
            config.plugin_topics.clone(),
            Arc::clone(&store),
            &plugin_settings,
            config.plugin_hint_gap,
        ),
    )?;
    let timer = PublishTimer::spawn(Arc::clone(&role), config.publish_every);
    let janitor = config.janitor(store, Arc::clone(&role), janitor_pits, budget);
    Ok(Assembled {
        cluster_health: slot,
        get_hedge,
        async_search,
        search_queue: None,
        events: bus,
        plugin_settings,
        notifier,
        router,
        cat_help,
        search,
        role,
        bulk,
        timer,
        janitor,
        drain,
        #[cfg(feature = "coordinator")]
        tasks,
        #[cfg(feature = "coordinator")]
        ism_backend,
        #[cfg(feature = "coordinator")]
        ip2geo,
        #[cfg(feature = "coordinator")]
        schedules,
        tail: None,
        budget: budget.clone(),
        cache_records,
        repair: Arc::default(),
        gc: Arc::default(),
        holder: Arc::default(),
        quorum_log: Arc::default(),
        cost: Arc::default(),
        #[cfg(all(feature = "reader", feature = "writer"))]
        state_admin: state_admin_slot,
        #[cfg(all(feature = "reader", feature = "writer"))]
        quorum_force: quorum_force_slot,
        snapshot_peers: config.live.snapshot_ebs.peers.clone(),
        registers: config.registers.clone(),
    })
}
