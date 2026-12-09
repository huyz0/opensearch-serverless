//! A node's configuration, read from named variables.
//!
//! The lookup is a function, so a test supplies variables without the process environment.

use std::net::SocketAddr;

use oss_janitor::settings::{ORPHAN_SLICE_BUDGET, ORPHAN_SLICE_INTERVAL_MILLIS};

use crate::tail_overlay::REFRESH_VISIBILITY;

mod activation;
pub(super) mod apply;
pub(super) mod authoring;
pub(super) mod commits;
pub(super) mod edge;
pub(super) mod geo;
pub(super) mod ltr;
pub(super) mod membership;
pub(super) mod ml;
mod packs;
pub(super) mod page_cache;
pub(super) mod plugin_policy;
pub(super) mod plugins;
mod reader_ramp;
pub(super) mod replication;
pub(super) mod roles;
pub(super) mod search_queue;
pub(super) mod search_slots;
pub(super) mod snapshots;
pub(super) mod sql;
mod store;
mod store_debug;
mod tenant;
pub(super) mod write_limit;

pub use store::StoreChoice;

/// The smallest memory total the pools' shares make workable.
pub const MIN_MEMORY_BYTES: usize = 512 << 20;
pub(crate) const WRITE_BUFFER_PERCENT: usize = 15;

/// How a node is configured.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeConfig {
    /// This node's stable id.
    pub node_id: String,
    /// The cluster's name, as health reports it.
    pub cluster: String,
    /// The deployment's base in the store: empty, or ending in `/`.
    pub base: String,
    /// Where blobs live.
    pub store: StoreChoice,
    /// Where the HTTP server listens.
    pub http: SocketAddr,
    /// Where the transport server listens (port 0 for any free port).
    pub transport: SocketAddr,
    /// The transport address this node's lease carries; the bound one when unset.
    pub advertise: Option<String>,
    /// The node's memory, split into pools.
    pub memory_bytes: usize,
    /// How far ahead a lease renewal stamps its expiry.
    pub lease_ttl_millis: i64,
    /// How often the node reads the fleet's leases again; unset, as often as a lease is renewed (a third of its lifetime).
    pub lease_refresh_millis: Option<u64>,
    /// `serverless.lease.peer_view`: take the fleet view from a peer that read the store lately. Off by default.
    pub lease_peer_view: bool,
    /// How long a writer trusts an index it read before confirming it by the change stripes; zero reads every lookup.
    pub index_confirm_millis: u64,
    /// How often the janitor sweeps and the dead-log pass runs; also the first wait before a dead node's log is tried again.
    pub janitor_every_millis: u64,
    /// `serverless.janitor.dry_run`: count what the janitor would delete and delete nothing. Off by default.
    pub janitor_dry_run: bool,
    /// `serverless.buckets.enabled`: own and publish a shard whose index
    /// descriptor names a bucket through the bucket. Off by default.
    pub buckets_enabled: bool,
    /// Whether a node serves index templates and ingest pipelines.
    pub authoring: authoring::AuthoringConfig,
    /// The plugin system's policy.
    pub plugin_policy: plugin_policy::PluginPolicy,
    /// What a node serves of snapshots, and the names it refuses.
    pub snapshots: snapshots::SnapshotConfig,
    /// What a node serves of cross-cluster replication.
    pub replication: replication::ReplicationConfig,
    /// `serverless.plugins.upstreams`: `http(s)` bases of Java nodes that serve the plugins not ported; none by default.
    pub plugin_upstreams: Vec<String>,
    /// `serverless.plugins.max_request_bytes`.
    pub plugin_max_request_bytes: u64,
    /// `serverless.plugins.timeout`, in milliseconds.
    pub plugin_timeout_millis: u64,
    /// `OSS_PLUGIN_HINT_GAP_MS`: the shortest time between two announcements of one plugin topic.
    pub plugin_hint_gap_millis: u64,
    /// `serverless.search.drain.settle`, in milliseconds: how long a drain waits for the lease to lose the search role; two thirds of the lease TTL unless set.
    pub drain_settle_millis: u64,
    /// `serverless.activation.hibernate_after_millis`; 0 never hibernates.
    pub hibernate_after_millis: u64,
    /// `serverless.search.commit_push.enabled`: push a published commit to the
    /// shard's other readers. On, but off by default with the tail overlay on
    /// (the overlay serves freshness, and the push made its readers reopen cold).
    pub commit_push: bool,
    /// `serverless.activation.give_back_after_millis`; 0 never gives back.
    pub give_back_after_millis: u64,
    /// `OSS_RETIRE_TIMEOUT_MS`: how long a node told to stop spends publishing
    /// its shards and giving their heads back; 0 skips it (the lease takes them).
    pub retire_timeout_millis: u64,
    /// `serverless.activation.max_shards`; 0 is no cap.
    pub max_shards: usize,
    /// `serverless.activation.evict_after_millis`; 0 never evicts.
    pub evict_after_millis: u64,
    /// `serverless.activation.evict_headroom_percent`.
    pub evict_headroom_percent: u64,
    /// `OSS_WRITE_PIPELINE_DEPTH`: write groups of one shard that wait on the log together.
    pub write_pipeline_depth: u64,
    /// `serverless.search.prune.bloom_max_terms`.
    pub prune_bloom_max_terms: u64,
    /// `serverless.activation.pinned_indexes`, split at commas.
    pub pinned_indexes: Vec<String>,
    /// `serverless.activation.hand_off.enabled`.
    pub hand_off: bool,
    /// `serverless.placement.hand_back.enabled`.
    pub hand_back: bool,
    /// `serverless.wal.node_log.commits.staging`: the starting checkpoint age (60,000 ms) when commits are staged, else none; the cluster register then sets it.
    pub commit_checkpoint_millis: Option<u64>,
    /// `OSS_NODE_PACKS` and its two sizes: how small segment blobs are packed, else none.
    pub node_packs: Option<crate::writer::PackConfig>,
    /// `serverless.wal.node_log.commits.logged` and `.open_from_logged`: what staged commits do besides staging.
    pub commit_logged: commits::Logged,
    /// `serverless.ltr.enabled` (`OSS_LTR`): serve the learning to rank store. Off by default.
    pub ltr: bool,
    /// `serverless.sql.enabled` (`OSS_SQL`): serve the SQL endpoint. On by default.
    pub sql: bool,
    /// `serverless.ppl.enabled` (`OSS_PPL`): serve the PPL endpoint. On by default.
    pub ppl: bool,
    /// The SQL row and request bounds.
    pub sql_bounds: sql::Bounds,
    /// The ported plugins' switches (`OSS_ISM`, `OSS_AD`, `OSS_ML`, `OSS_OBSERVABILITY`).
    pub plugins: plugins::Switches,
    /// The `sltr` window and model cache bounds.
    pub ltr_bounds: ltr::Bounds,
    /// `serverless.scripting.cache_ttl_seconds`: seconds a stored script is trusted before the set is checked.
    pub script_cache_ttl_secs: u64,
    /// `serverless.security.enabled`: serve the security configuration API. On when an administrator is configured, off otherwise.
    pub security: bool,
    /// The static administrator's name and bcrypt hash (`OSS_SECURITY_ADMIN_USER`, `OSS_SECURITY_ADMIN_HASH`).
    pub security_admin: Option<(String, String)>,
    /// The JSON Web Token domain (`OSS_SECURITY_JWT_*`), when a key is set.
    pub security_jwt: Option<crate::security_setting::JwtSettings>,
    /// The LDAP domain (`OSS_SECURITY_LDAP_*`), when a URL is set.
    pub security_ldap: Option<crate::security_ldap::LdapSettings>,
    /// The SAML domain's node-local values: its exchange key and a metadata file.
    pub security_saml: crate::security_setting::saml::SamlBoot,
    /// The trusted-proxy and anonymous domains (`OSS_SECURITY_PROXY_*`, `OSS_SECURITY_ANONYMOUS_AUTH`).
    pub security_front: crate::security_setting::FrontSettings,
    /// The audit log (`OSS_SECURITY_AUDIT_*`).
    pub security_audit: crate::security_setting::AuditSettings,
    /// `OSS_SECURITY_REFRESH_MS`: how long a snapshot of the security configuration is used.
    pub security_refresh_millis: u64,
    /// `serverless.knn.enabled`.
    pub knn: bool,
    /// `serverless.nested.enabled`.
    pub nested: bool,
    /// `serverless.geospatial.index_fields` and `.max_buckets_per_request`.
    pub geo: geo::Geo,
    /// What one ML agent run is bounded by.
    pub ml_agent: ml::AgentBounds,
    /// `serverless.reader.vector_warm.at_open`.
    pub vector_warm_at_open: bool,
    /// `OSS_LOG_WINDOW_MILLIS`: the write-log window, 100, 200 or 250.
    pub log_window: write_limit::log_window::LogWindow,
    /// `OSS_READER_RAMP_MAX_SECS` and `OSS_READER_RAMP_MIN_SECS`: a joining reader's slow start.
    pub reader_ramp: reader_ramp::Secs,
    /// Where hints about the fleet come from (`serverless.membership.*`).
    pub membership: membership::Settings,
    /// `OSS_SCRIPTING_PAINLESS_NATIVE_COMPILE`: compile Painless source here (default on).
    pub painless_native_compile: bool,
    /// What the `extensions` and `training` pools take from the page cache.
    pub pool_sizes: budget::PoolSizes,
    /// `serverless.extensions.replay_fuel_factor`: a replayed call's fuel and memory, times its record's.
    pub extensions_replay_factor: u64,
    /// `OSS_STORE_USAGE`: count the store's requests and bytes per index and serve them at `GET /_serverless/usage`.
    pub store_usage: bool,
    /// `OSS_STORE_USAGE_MAX_INDICES`: how many indices the usage tracks before counting the rest together.
    pub store_usage_max_indices: usize,
    /// `OSS_TENANT_LEVELS`: `off`, `observe` or `enforce`; only `enforce` slows a tenant.
    pub tenant_levels: &'static str,
    /// `OSS_TENANT_BUDGET_PER_MINUTE`: the cost units a minute a tenant may use before its level rises (large tier).
    pub tenant_budget_per_minute: u64,
    /// `OSS_TENANT_BUDGET_SMALL`: the small tier's budget.
    pub tenant_budget_small: u64,
    /// `OSS_TENANT_BUDGET_STANDARD`: the standard tier's budget.
    pub tenant_budget_standard: u64,
    /// `OSS_TENANT_DEFAULT_TIER`: the tier of an index that sets none: `small`, `standard`, `large` or empty for the mode's.
    pub tenant_default_tier: &'static str,
    /// `OSS_TENANT_TICK_MS`: how often tenant levels are stepped.
    pub tenant_tick_millis: u64,
    /// `serverless.write.backpressure.*`: what limits the writes waiting on the log.
    pub write_limit: oss_writer::admission::LimiterConfig,
    /// `OSS_SEARCH_*`: the gate that orders searches under pressure; 0 slots is off.
    pub search_slots: crate::search_slots::Config,
    /// `OSS_SEARCH_QUEUE_*` and `OSS_HTTP_MAX_CONNECTIONS`; `size` 0 is off.
    pub search_queue: crate::search_queue::Config,
    /// `OSS_EDGE_*`: the HTTP/2 front; no listener unless one is named.
    pub edge: edge::EdgeSettings,
    /// `OSS_PAGE_CACHE_DIR` and `OSS_PAGE_CACHE_BYTES`: a disk tier for the page cache.
    pub page_cache: Option<page_cache::DiskCache>,
    /// The page cache's resident bound, eviction chances and file limits.
    pub tuning: page_cache::Tuning,
    /// `OSS_ROLES`: the lease's roles, `ingest` and `search`; none is coordinating-only.
    pub roles: Vec<&'static str>,
    /// How often the one sweeping node removes expired tombstones; 0 is off.
    pub tombstone_sweep_millis: u64,
    /// `serverless.janitor.orphan_slice_budget`: containers a slice judges; 0 is off.
    pub orphan_slice_budget: usize,
    /// `serverless.janitor.orphan_slice_interval_millis`.
    pub orphan_slice_millis: u64,
    /// `serverless.takeover.proactive.enabled`: take a dead node's named shards early.
    pub proactive_takeover: bool,
    /// `serverless.lease.early_revoke` (`OSS_LEASE_EARLY_REVOKE`).
    pub early_revoke: bool,
    /// Whether a node that cannot reap a dead node reads its lease less often
    /// (`OSS_DEAD_LEASE_BACKOFF`, off).
    pub dead_lease_backoff: bool,
    /// `serverless.takeover.proactive.reapers`.
    pub proactive_reapers: usize,
    /// `serverless.takeover.proactive.rust_reapers_only`.
    pub proactive_rust_reapers_only: bool,
    /// `serverless.takeover.proactive.max_concurrent`.
    pub proactive_max_concurrent: usize,
    /// `serverless.takeover.proactive.pass_millis`.
    pub proactive_pass_millis: u64,
    /// `serverless.writer.merge.*`: merging a shard's small segments.
    pub merge: crate::writer::MergeConfig,
    /// `serverless.search.shard_action.enabled`: the Java shell's forwarded shard search.
    pub search_shard_action: bool,
    /// `serverless.search.shard_action.max_lease_age_millis`.
    pub search_shard_max_lease_age_millis: u64,
    /// `serverless.search.shard_action.max_concurrent`.
    pub search_shard_max_concurrent: usize,
    /// `serverless.search.tail_overlay.enabled`: writers push acknowledged writes to readers.
    pub tail_overlay: bool,
    /// `serverless.search.refresh_visibility`: `owner`, `serving` or `everywhere`.
    pub refresh_visibility: &'static str,
    /// How often the node reads cluster state and swaps a digest with a peer.
    pub meta: meta_timing::MetaTiming,
}

impl NodeConfig {
    /// The configuration `get` names; a variable it does not know is unset.
    ///
    /// # Errors
    ///
    /// A message naming the variable that is missing or unusable.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let required = |key: &str| {
            get(key)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| format!("{key} is required"))
        };
        let or = |key: &str, default: &str| {
            get(key)
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| default.to_owned())
        };
        let node_id = required("OSS_NODE_ID")?;
        let store = StoreChoice::read(&required)?;
        let base = or("OSS_BASE", "");
        if !base.is_empty() && !base.ends_with('/') {
            return Err(format!("OSS_BASE [{base}] must be empty or end in /"));
        }
        let http = or("OSS_HTTP_ADDR", "127.0.0.1:9200")
            .parse()
            .map_err(|e| format!("OSS_HTTP_ADDR: {e}"))?;
        let memory_bytes: usize = or("OSS_MEMORY_BYTES", &(1usize << 30).to_string())
            .parse()
            .map_err(|e| format!("OSS_MEMORY_BYTES: {e}"))?;
        if memory_bytes < MIN_MEMORY_BYTES {
            return Err(format!(
                "OSS_MEMORY_BYTES [{memory_bytes}] is below the {MIN_MEMORY_BYTES} the pools need"
            ));
        }
        let lease_ttl_millis = lease_timing::ttl_millis(&get)?;
        let lease_refresh_millis = lease_timing::refresh_millis(&get)?;
        let index_confirm_millis: u64 = or("OSS_INDEX_CONFIRM_MS", "5000")
            .parse()
            .map_err(|e| format!("OSS_INDEX_CONFIRM_MS: {e}"))?;
        let bounded = |key: &str, default: &str, low: u64, high: u64| -> Result<u64, String> {
            let value: u64 = or(key, default)
                .parse()
                .map_err(|e| format!("{key}: {e}"))?;
            if (low..=high).contains(&value) {
                Ok(value)
            } else {
                Err(format!("{key} [{value}] is not within {low} to {high}"))
            }
        };
        let flag = |key: &str, default: &str| match or(key, default).as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            other => Err(format!("{key} is [{other}], not true or false")),
        };
        let janitor_every_millis = bounded("OSS_JANITOR_EVERY_MS", "60000", 1, u64::MAX)?;
        let lease_peer_view = flag("OSS_LEASE_PEER_VIEW", "false")?;
        let janitor_dry_run = flag("OSS_JANITOR_DRY_RUN", "false")?;
        let buckets_enabled = flag("OSS_BUCKETS_ENABLED", "false")?;
        let snapshots = snapshots::read(&flag, &or)?;
        let authoring = authoring::read(&flag)?;
        let plugin_policy = plugin_policy::read(&or);
        let plugin_upstreams = or("OSS_PLUGIN_UPSTREAMS", "")
            .split(',')
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let plugin_max_request_bytes =
            bounded("OSS_PLUGIN_MAX_REQUEST_BYTES", "10485760", 1, 1 << 40)?;
        let plugin_timeout_millis = bounded("OSS_PLUGIN_TIMEOUT_MS", "30000", 1, 3_600_000)?;
        let plugin_hint_gap_millis = bounded("OSS_PLUGIN_HINT_GAP_MS", "10000", 1000, 3_600_000)?;
        let drain_settle_millis = lease_timing::drain_settle(lease_ttl_millis, &bounded)?;
        let tail_overlay = flag("OSS_TAIL_OVERLAY", "true")?;
        // `auto` follows the tail overlay: on while it is off.
        let commit_push = match or("OSS_COMMIT_PUSH", "auto").as_str() {
            "auto" => !tail_overlay,
            "true" => true,
            "false" => false,
            other => {
                return Err(format!(
                    "OSS_COMMIT_PUSH is [{other}], not auto, true or false"
                ));
            }
        };
        let proactive_takeover = flag("OSS_PROACTIVE_TAKEOVER", "true")?;
        let hibernate_after_millis = bounded("OSS_HIBERNATE_AFTER_MS", "0", 0, 604_800_000)?;
        let give_back_after_millis = bounded("OSS_GIVE_BACK_AFTER_MS", "0", 0, 86_400_000)?;
        let retire_timeout_millis = bounded("OSS_RETIRE_TIMEOUT_MS", "25000", 0, 3_600_000)?;
        let max_shards = bounded("OSS_MAX_SHARDS", "0", 0, 1_000_000)?;
        let evict_after_millis = bounded("OSS_EVICT_AFTER_MS", "60000", 0, 604_800_000)?;
        let evict_headroom_percent = bounded("OSS_EVICT_HEADROOM_PCT", "0", 0, 100)?;
        let pinned_indexes = activation::pinned(&or("OSS_PINNED_INDEXES", ""));
        let hand_off = flag("OSS_HAND_OFF", "false")?;
        let hand_back = flag("OSS_HAND_BACK", "false")?;
        let (commit_checkpoint_millis, commit_logged) = commits::read(&flag)?;
        let knn = flag("OSS_KNN", "true")?;
        let pool_sizes = budget::read(&bounded)?;
        let extensions_replay_factor = bounded("OSS_EXTENSIONS_REPLAY_FUEL_FACTOR", "16", 1, 1024)?;
        let (ltr, ltr_bounds) = (flag("OSS_LTR", "true")?, ltr::read(&bounded)?);
        let plugins = plugins::read(&flag, &bounded, &or)?;
        let (sql, sql_bounds) = (flag("OSS_SQL", "true")?, sql::read(&bounded)?);
        let script_cache_ttl_secs = bounded("OSS_SCRIPT_CACHE_TTL", "10", 1, 3_600)?;
        let security_refresh_millis = bounded("OSS_SECURITY_REFRESH_MS", "10000", 1000, 3_600_000)?;
        let (security_admin, security_jwt) = crate::security_setting::read(&get)?;
        let security = flag("OSS_SECURITY", &security_admin.is_some().to_string())?;
        let store_usage = flag("OSS_STORE_USAGE", "true")?;
        let store_usage_max_indices = bounded("OSS_STORE_USAGE_MAX_INDICES", "1000", 1, 1_000_000)?;
        let (tenant_levels, tenant_default_tier) = tenant::read(&or)?;
        let tenant_budget_per_minute =
            bounded("OSS_TENANT_BUDGET_PER_MINUTE", "2000", 1, 100_000_000)?;
        let tenant_budget_small = bounded("OSS_TENANT_BUDGET_SMALL", "20", 1, 100_000_000)?;
        let tenant_budget_standard = bounded("OSS_TENANT_BUDGET_STANDARD", "200", 1, 100_000_000)?;
        let tenant_tick_millis = bounded("OSS_TENANT_TICK_MS", "10000", 10, 3_600_000)?;
        let write_limit = write_limit::read(&bounded)?;
        let search_slots = search_slots::read(&bounded)?;
        let page_cache = page_cache::read(&or("OSS_PAGE_CACHE_DIR", ""), &bounded, &flag)?;
        let roles = roles::read(get("OSS_ROLES"))?;
        let proactive_rust_reapers_only = flag("OSS_PROACTIVE_RUST_REAPERS_ONLY", "true")?;
        let proactive_reapers = bounded("OSS_PROACTIVE_REAPERS", "2", 1, 16)?;
        let proactive_max_concurrent = bounded("OSS_PROACTIVE_MAX_CONCURRENT", "16", 1, 64)?;
        let tombstone_sweep_millis = bounded("OSS_TOMBSTONE_SWEEP_MS", "3600000", 0, 604_800_000)?;
        let orphan_slice_budget = ORPHAN_SLICE_BUDGET
            .parse(&or(
                "OSS_ORPHAN_SLICE_BUDGET",
                &ORPHAN_SLICE_BUDGET.default().to_string(),
            ))
            .map_err(|e| format!("OSS_ORPHAN_SLICE_BUDGET: {e}"))?;
        let orphan_slice_millis = ORPHAN_SLICE_INTERVAL_MILLIS
            .parse(&or(
                "OSS_ORPHAN_SLICE_MS",
                &ORPHAN_SLICE_INTERVAL_MILLIS.default().to_string(),
            ))
            .map_err(|e| format!("OSS_ORPHAN_SLICE_MS: {e}"))?;
        let proactive_pass_millis = bounded("OSS_PROACTIVE_PASS_MS", "60000", 1, 3_600_000)?;
        let search_shard_action = flag("OSS_SEARCH_SHARD_ACTION", "true")?;
        let search_shard_max_lease_age_millis = bounded(
            "OSS_SEARCH_SHARD_ACTION_MAX_LEASE_AGE_MILLIS",
            "10000",
            1,
            3_600_000,
        )?;
        let search_shard_max_concurrent =
            bounded("OSS_SEARCH_SHARD_ACTION_MAX_CONCURRENT", "2", 1, 256)?;
        let meta = meta_timing::parse(&bounded)?;
        let refresh_visibility = REFRESH_VISIBILITY
            .parse(&or("OSS_REFRESH_VISIBILITY", REFRESH_VISIBILITY.default()))
            .map_err(|e| format!("OSS_REFRESH_VISIBILITY: {e}"))?;
        Ok(Self {
            node_id,
            cluster: or("OSS_CLUSTER", "opensearch-serverless"),
            base,
            store,
            http,
            transport: or("OSS_TRANSPORT_ADDR", "127.0.0.1:9300")
                .parse()
                .map_err(|e| format!("OSS_TRANSPORT_ADDR: {e}"))?,
            advertise: get("OSS_ADVERTISE_ADDR").filter(|v| !v.is_empty()),
            memory_bytes,
            lease_ttl_millis,
            lease_refresh_millis,
            lease_peer_view,
            index_confirm_millis,
            janitor_every_millis,
            tombstone_sweep_millis,
            write_limit,
            search_slots,
            search_queue: search_queue::read(&bounded, search_slots.slots)?,
            edge: edge::read(&get, &bounded)?,
            tuning: page_cache::read_tuning(page_cache.is_some(), &bounded, &flag)?,
            page_cache,
            roles,
            orphan_slice_budget: usize::try_from(orphan_slice_budget).unwrap_or(0),
            orphan_slice_millis: u64::try_from(orphan_slice_millis).unwrap_or(u64::MAX),
            janitor_dry_run,
            buckets_enabled,
            snapshots,
            replication: replication::read(&flag, &or)?,
            authoring,
            plugin_policy,
            plugin_upstreams,
            plugin_max_request_bytes,
            plugin_timeout_millis,
            plugin_hint_gap_millis,
            drain_settle_millis,
            hibernate_after_millis,
            commit_push,
            give_back_after_millis,
            retire_timeout_millis,
            max_shards: usize::try_from(max_shards).unwrap_or(0),
            evict_after_millis,
            evict_headroom_percent,
            write_pipeline_depth: bounded("OSS_WRITE_PIPELINE_DEPTH", "8", 1, 64)?,
            prune_bloom_max_terms: bounded("OSS_PRUNE_BLOOM_MAX_TERMS", "256", 0, 512)?,
            pinned_indexes,
            hand_off,
            hand_back,
            commit_checkpoint_millis,
            commit_logged,
            node_packs: packs::read(&flag, &bounded)?,
            ltr,
            sql,
            ppl: flag("OSS_PPL", "true")?,
            sql_bounds,
            plugins,
            ltr_bounds,
            script_cache_ttl_secs,
            security,
            security_admin,
            security_jwt,
            security_ldap: crate::security_setting::read_ldap(&get)?,
            security_saml: crate::security_setting::read_saml_boot(&get)?,
            security_front: crate::security_setting::read_front(&get)?,
            security_audit: crate::security_setting::read_audit(&get)?,
            security_refresh_millis,
            knn,
            nested: flag("OSS_NESTED", "true")?,
            geo: geo::read(&flag, &bounded)?,
            ml_agent: ml::read(&bounded)?,
            vector_warm_at_open: flag("OSS_VECTOR_WARM_AT_OPEN", "false")?,
            log_window: write_limit::log_window::read(&get)?,
            reader_ramp: reader_ramp::read(&get)?,
            membership: membership::read(&or, &flag, &bounded)?,
            painless_native_compile: flag("OSS_SCRIPTING_PAINLESS_NATIVE_COMPILE", "true")?,
            pool_sizes,
            extensions_replay_factor,
            store_usage,
            tenant_levels,
            tenant_budget_per_minute,
            tenant_budget_small,
            tenant_budget_standard,
            tenant_default_tier,
            tenant_tick_millis,
            store_usage_max_indices: usize::try_from(store_usage_max_indices).unwrap_or(1000),
            proactive_takeover,
            early_revoke: flag("OSS_LEASE_EARLY_REVOKE", "true")?,
            dead_lease_backoff: flag("OSS_DEAD_LEASE_BACKOFF", "false")?,
            proactive_reapers: usize::try_from(proactive_reapers).unwrap_or(2),
            proactive_rust_reapers_only,
            proactive_max_concurrent: usize::try_from(proactive_max_concurrent).unwrap_or(16),
            proactive_pass_millis,
            merge: crate::writer::MergeConfig::read(&get)?,
            search_shard_action,
            search_shard_max_lease_age_millis,
            search_shard_max_concurrent: usize::try_from(search_shard_max_concurrent).unwrap_or(2),
            tail_overlay,
            refresh_visibility,
            meta,
        })
    }
}
mod budget;
mod lease_timing;
pub(crate) mod meta_timing;
#[cfg(test)]
mod tests;
