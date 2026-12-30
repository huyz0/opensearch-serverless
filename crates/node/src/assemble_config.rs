//! How a node is sized and named.

use std::time::Duration;

use oss_format::MAX_POINT_IN_TIME_BYTES;
use oss_janitor::gc;
use oss_meta::DeleteMode;
use oss_writer::bulk::StreamConfig;

/// How a node is sized and named.
#[derive(Clone, Debug)]
pub struct Config {
    /// The deployment's base in the store (empty, or ending in `/`).
    pub base: String,
    /// This node's id.
    pub node_id: String,
    /// The six bytes time-based ids are made with.
    pub address: [u8; 6],
    /// The bytes of `_bulk` bodies in flight, node wide.
    pub bulk_bytes: usize,
    /// The bulks that may hold a share at once.
    pub bulk_holders: usize,
    /// How a `_bulk` body streams.
    pub bulk: StreamConfig,
    /// How long a store call waits for a free I/O buffer before it is refused as busy; zero refuses at once.
    pub store_buffer_wait: Duration,
    /// The buffer a point-in-time request holds.
    pub pit_buffer_bytes: usize,
    /// Whether a create inherits from the matching index template (one more GET).
    pub index_templates: bool,
    /// Whether ingest pipelines are served and run by the writes that name them.
    pub ingest_pipelines: bool,
    /// Whether the fleet writes the quorum write log
    /// (`serverless.wal.node_log.quorum.enabled`): a create may then name
    /// `index.serverless.write_log: quorum`.
    pub quorum_writes: bool,
    /// Whether every index is `ebs` (`serverless.state.shards.backend:
    /// group`): a create naming no storage mode makes one, `hybrid` and
    /// restores are refused, and no index joins a shared bucket.
    pub ebs_only: bool,
    /// The most distinct ip2geo buckets one write request reads; the rest of its addresses are skipped.
    pub geo_max_buckets: usize,
    /// `serverless.geospatial.max_download_bytes`: the largest datasource download.
    pub geo_max_download_bytes: u64,
    /// `serverless.geospatial.refresh_tick_seconds`: the time between refresh ticks.
    pub geo_tick_secs: u64,
    /// `serverless.ml.agent.*`: what one agent run is bounded by.
    pub ml_agent: crate::ml_route::AgentLimits,
    /// The plugin switches a running node follows.
    pub live: crate::plugin_gates::PluginGates,
    /// The live members as the node's lease thread last saw them, for a
    /// create that checks every node serves `ebs` indices; none refuses them.
    pub fleet: Option<std::sync::Arc<crate::writer::LiveLeases>>,
    /// This process's ephemeral id, as its lease names it: changes on every
    /// restart. Empty where no lease is kept.
    pub ephemeral_id: String,
    /// `serverless.sql.size_limit`: the most rows a statement returns.
    pub sql_size_limit: usize,
    /// `serverless.sql.max_request_bytes`: the largest request body.
    pub sql_max_request_bytes: usize,
    /// `serverless.sql.max_buckets`: the most groups a statement reads.
    pub sql_max_buckets: usize,
    /// `OSS_PLUGINS`: the plugin policy text; empty names no plugin.
    pub plugin_policy: String,
    /// `serverless.plugins.grpc.enabled`: load the gRPC plugins the policy names.
    pub plugins_grpc: bool,
    /// `serverless.plugins.native.enabled`: load the native libraries the policy names.
    pub plugins_native: bool,
    /// `serverless.plugins.native.stuck_action` and `max_stuck`.
    pub plugins_native_stuck: crate::plugins::NativeStuck,
    /// `serverless.ltr.max_window`: the most hits an `sltr` rescore scores.
    pub ltr_max_window: usize,
    /// `serverless.ltr.cache_ttl`, in seconds.
    pub ltr_cache_ttl_secs: u64,
    /// `serverless.ltr.cache_bytes`: what the model cache may hold.
    pub ltr_cache_bytes: usize,
    /// `serverless.scripting.cache_ttl_seconds`: seconds a stored script is trusted before the set is checked.
    pub script_cache_ttl_secs: u64,
    /// `serverless.security.enabled`: serve the security configuration API.
    pub security: bool,
    /// The branch deployment this node serves, `None` for a source or plain
    /// cluster: API and on-behalf-of tokens admit only where issued (ADR 0216).
    pub deployment: Option<std::sync::Arc<str>>,
    /// The static administrator's name and bcrypt hash, needed with security on.
    pub security_admin: Option<(String, String)>,
    /// The JSON Web Token domain, when a key is set.
    pub security_jwt: Option<crate::security_setting::JwtSettings>,
    /// The LDAP domain, when configured.
    pub security_ldap: Option<crate::security_ldap::LdapSettings>,
    /// The SAML domain, when configured.
    pub security_saml: crate::security_setting::saml::SamlBoot,
    /// The trusted-proxy and anonymous domains.
    pub security_front: crate::security_setting::FrontSettings,
    /// The secret a front presents with a verified client-certificate name; none without a front that verifies certificates.
    pub trusted_secret: Option<String>,
    /// The audit log.
    pub security_audit: crate::security_setting::AuditSettings,
    /// Where the write routes find the audit log once security is assembled.
    pub write_audit: crate::security_audit::writes::Slot,
    /// How long a snapshot of the security configuration is used.
    pub security_refresh_millis: u64,
    /// The bcrypt cost an internal user's password is hashed at.
    pub security_bcrypt_cost: u32,
    /// The node's edge certificates, for the certificate APIs; none outside a booted node.
    pub security_certs: Option<std::sync::Arc<crate::security_certs::Certificates>>,
    /// `serverless.geospatial.index_fields`: whether a create accepts `geo_point` fields.
    pub geo: bool,
    /// Whether the read-only snapshot routes are served: `serverless.snapshots.enabled`.
    pub snapshots: bool,
    /// Whether a snapshot can be taken: `serverless.snapshots.take.enabled`, beside `snapshots`.
    pub snapshots_take: bool,
    /// `serverless.snapshots.take.capture_aliases`: a take records each index's aliases.
    pub snapshots_capture_aliases: bool,
    /// `serverless.snapshots.take.partial_shards`: a `partial` take records the shards that published nothing.
    pub snapshots_partial_shards: bool,
    /// `serverless.snapshots.take.capture_global_state`: a take with `include_global_state: true` records the global state.
    pub snapshots_capture_global_state: bool,
    /// Whether a shallow snapshot can be restored: `serverless.snapshots.restore.enabled`.
    pub snapshots_restore: bool,
    /// `serverless.snapshots.restore.background.*`: a restore may copy on a thread of its own.
    pub restore_background: crate::restore_background::Settings,
    /// `serverless.snapshots.stock.enabled`: restore from a stock OpenSearch repository, beside `snapshots_restore`.
    pub snapshots_stock: bool,
    /// `serverless.snapshots.stock.fs_roots` and `serverless.snapshots.stock.s3_roots`: where a stock repository may sit.
    pub stock_roots: (String, String),
    /// `OSS_REPLICATION_REMOTE_ROOTS`: the directories and `bucket[/prefix]` roots a replication remote may sit under, as (directories, s3 roots); none by default, so no remote is readable.
    pub replication_remote_roots: (String, String),
    /// `serverless.replication.enabled` (`OSS_REPLICATION`): the cluster default of cross-cluster replication. On by default; nothing is polled until a replication is started.
    pub replication: bool,
    /// `serverless.snapshots.stock.restore_fanout`: how many metadata blobs a stock restore reads at once.
    pub stock_fanout: usize,
    /// `serverless.snapshots.stock.export.enabled`: export a snapshot into a stock repository.
    pub snapshots_stock_export: bool,
    /// `serverless.snapshots.stock.export.fs_roots` and `serverless.snapshots.stock.export.s3_roots`: where an export may write.
    pub stock_export_roots: (String, String),
    /// The endpoint a stock `s3` repository is read through; none when this node's store is a directory.
    pub stock_s3: Option<crate::stock_s3::SourceS3>,
    /// `serverless.plugins.upstreams`: Java nodes serving unported plugins; none proxies nothing.
    pub plugin_upstreams: Vec<String>,
    /// `serverless.plugins.max_request_bytes`: the most a proxied body may be.
    pub plugin_max_request_bytes: u64,
    /// `serverless.plugins.timeout`: the wait for a proxied request's connect and answer.
    pub plugin_timeout: Duration,
    /// How a point in time's register is deleted.
    pub delete_mode: DeleteMode,
    /// How often the publish timer runs a pass.
    pub publish_every: Duration,
    /// `serverless.wal.node_log.publish_max_age_millis`.
    pub publish_age_millis: u64,
    /// `serverless.publish.max_unpublished_operations`.
    pub publish_max_operations: u64,
    /// The write log's window, which a due time rounds up to.
    pub publish_tick_millis: u64,
    /// How long a writer shard may go unused before it hibernates; 0 never.
    pub hibernate_after_millis: u64,
    /// How long a hibernated shard may sleep before its head is given back; 0 never.
    pub give_back_after_millis: u64,
    /// The most writer shards this node holds; 0 no cap.
    pub max_shards: usize,
    /// How long a shard must be unused before a node at its cap lets it go; 0 never.
    pub evict_after_millis: u64,
    /// Whether idle shards are handed to a member with room.
    pub hand_off: bool,
    /// Whether busy shards go to the node placement names.
    pub hand_back: bool,
    /// Whether a shard reserves its memory before it opens, refused past the
    /// `writer_shards` pool, rather than only being counted (ADR 0219).
    pub reserve_shards: bool,
    /// Checkpoint age of staged commits; none writes each register.
    pub commit_checkpoint_millis: Option<u64>,
    /// How small segment blobs are packed; none writes a blob each.
    pub node_packs: Option<crate::writer::PackConfig>,
    /// Whether commits publish only after holders confirm copies: no
    /// publish until the boot installs the copy gates.
    pub copy_gates: bool,
    /// Whether staged commits ride the node log; needs staging.
    pub commit_logged: crate::boot::Logged,
    /// Merging a shard's small segments.
    pub merge: crate::writer::MergeConfig,
    /// How far below the cap making room clears, as a percent of it.
    pub evict_headroom_percent: u64,
    /// Indexes whose shards are never let go of.
    pub pinned_indexes: Vec<String>,
    /// What limits the writes waiting on the log.
    pub write_limit: oss_writer::admission::LimiterConfig,
    /// How often the janitor runs a pass.
    pub janitor_every: Duration,
    /// How a janitor sweep behaves; it starts as a dry run.
    pub sweep: gc::Config,
    /// The most shards an index may have to be purged inside its delete;
    /// a larger one is purged at the reclaim.
    pub inline_purge_max_shards: u32,
    /// How often this node drains the reclaim queue.
    pub reclaim_every: Duration,
    /// Which ticks this node drains the reclaim queue on; none drains on
    /// every tick.
    pub reclaim_gate: Option<crate::drain_gate::DrainGate>,
    /// Where a plugin's change-hint topics are filed, the registry the core's
    /// topics are in; empty for a node that serves no hints.
    #[cfg(all(feature = "reader", feature = "writer"))]
    pub plugin_topics: crate::meta_hint::Topics,
    /// The shortest time between two announcements of one plugin topic.
    pub plugin_hint_gap: std::time::Duration,
    /// The most points in time that may be live for a janitor pass to run.
    pub janitor_max_views: usize,
    /// How long a janitor pass reuses its pin snapshot; 0 reads a fresh one
    /// each pass.
    pub janitor_pin_reuse_millis: u64,
    /// Protect disposable shard checkpoints during term sweeps.
    pub janitor_checkpoints: bool,
    /// A disk tier for the page cache: its directory and the most bytes of
    /// slots it holds; none keeps nothing past a read.
    pub page_cache_disk: Option<(std::path::PathBuf, u64)>,
    /// Local copies of the shards this node opens; none keeps none.
    pub local_copy: Option<crate::local_copy::Settings>,
    /// Keeps the disk tier across a clean restart, under this identity:
    /// what its page keys are keys of (the store, base and branch).
    pub page_cache_keep: Option<String>,
    /// Additional local disk bytes for Disk HNSW, or zero to disable staging.
    pub disk_hnsw_spill_bytes: u64,
    /// The most bytes of demand-filled pages kept resident; 0 leaves the
    /// engine's default.
    pub resident_page_bytes: u64,
    /// Eviction passes a page read more than once survives in the disk
    /// tier; 1 is the plain CLOCK.
    pub page_cache_eviction_chances: u8,
    /// How the page cache holds files read whole; the default is the engine's.
    pub page_cache_limits: FileLimits,
    /// How long a cached index is trusted before it is confirmed: a split
    /// here re-plans the retired unit's writes for this and a margin.
    pub index_confirm_millis: u64,
    /// The node-local files a route node's connections to a stock cluster
    /// use.
    pub stock_identity: StockIdentityFiles,
    /// Where the deployment's registers live: the object store's own by
    /// default; every metadata store is built over it.
    pub registers: crate::meta_registers::MetaRegisters,
}

impl Config {
    /// The defaults for node `node_id` under `base`.
    pub fn new(base: &str, node_id: &str, address: [u8; 6]) -> Self {
        Self {
            // ALLOC: two names, once a node.
            base: base.to_owned(),
            node_id: node_id.to_owned(),
            address,
            bulk_bytes: 64 << 20,
            bulk_holders: 64,
            bulk: StreamConfig::default(),
            store_buffer_wait: Duration::from_secs(5),
            pit_buffer_bytes: MAX_POINT_IN_TIME_BYTES,
            index_templates: false,
            ingest_pipelines: false,
            quorum_writes: false,
            ebs_only: false,
            fleet: None,
            ephemeral_id: String::new(),
            geo_max_buckets: 64,
            geo_max_download_bytes: 512 << 20,
            geo_tick_secs: 3_600,
            ml_agent: crate::ml_route::AgentLimits::default(),
            live: {
                let live = crate::plugin_gates::PluginGates::default();
                crate::plugin_gates::PluginGates::set(&live.async_search, true);
                crate::plugin_gates::PluginGates::set(&live.notifications, true);
                live
            },
            sql_size_limit: 200,
            sql_max_request_bytes: 1 << 20,
            sql_max_buckets: 10_000,
            plugin_policy: String::new(),
            plugins_grpc: true,
            plugins_native: true,
            plugins_native_stuck: crate::plugins::NativeStuck::default(),
            ltr_max_window: 1_000,
            ltr_cache_ttl_secs: 30,
            ltr_cache_bytes: 64 << 20,
            script_cache_ttl_secs: 10,
            security: false,
            deployment: None,
            security_admin: None,
            security_jwt: None,
            security_ldap: None,
            security_saml: crate::security_setting::saml::SamlBoot::default(),
            security_front: crate::security_setting::FrontSettings::default(),
            trusted_secret: None,
            security_audit: crate::security_setting::AuditSettings::default(),
            write_audit: crate::security_audit::writes::Slot::default(),
            security_refresh_millis: 10_000,
            security_bcrypt_cost: crate::security_route::DEFAULT_COST,
            security_certs: None,
            registers: crate::meta_registers::MetaRegisters::default(),
            geo: false,
            snapshots: false,
            snapshots_take: false,
            snapshots_capture_aliases: false,
            snapshots_partial_shards: false,
            snapshots_capture_global_state: false,
            snapshots_restore: false,
            restore_background: crate::restore_background::Settings::off(),
            snapshots_stock: false,
            stock_roots: (String::new(), String::new()),
            replication_remote_roots: (String::new(), String::new()),
            replication: true,
            stock_fanout: 8,
            snapshots_stock_export: false,
            stock_export_roots: (String::new(), String::new()),
            stock_s3: None,
            plugin_upstreams: Vec::new(),
            plugin_max_request_bytes: 10 << 20,
            plugin_timeout: Duration::from_secs(30),
            delete_mode: DeleteMode::Tombstone,
            publish_every: Duration::from_millis(250),
            publish_age_millis: 1_000,
            publish_max_operations: 10_000,
            publish_tick_millis: 250,
            hibernate_after_millis: 0,
            give_back_after_millis: 0,
            max_shards: 0,
            evict_after_millis: 60_000,
            hand_off: false,
            hand_back: false,
            reserve_shards: false,
            commit_checkpoint_millis: None,
            commit_logged: crate::boot::Logged::Off,
            node_packs: None,
            copy_gates: false,
            merge: crate::writer::MergeConfig::off(),
            evict_headroom_percent: 0,
            pinned_indexes: Vec::new(),
            write_limit: oss_writer::admission::LimiterConfig::default(),
            janitor_every: Duration::from_secs(60),
            sweep: gc::Config {
                dry_run: false,
                minimum_unreferenced_millis: 60_000,
                max_watched: 100_000,
                max_pinned: 100_000,
                relist_after_millis: 3_600_000,
            },
            inline_purge_max_shards: 16,
            reclaim_every: Duration::from_secs(60),
            reclaim_gate: None,
            #[cfg(all(feature = "reader", feature = "writer"))]
            plugin_topics: crate::meta_hint::Topics::default(),
            plugin_hint_gap: std::time::Duration::from_secs(10),
            janitor_max_views: 10_000,
            janitor_pin_reuse_millis: 0,
            janitor_checkpoints: false,
            page_cache_disk: None,
            local_copy: None,
            page_cache_keep: None,
            disk_hnsw_spill_bytes: 0,
            resident_page_bytes: 0,
            page_cache_eviction_chances: 1,
            page_cache_limits: FileLimits {
                heap_bytes: 0,
                spill_bytes: 0,
                demand_paging: true,
                max_inflight_bytes: 0,
            },
            index_confirm_millis: 5_000,
            stock_identity: StockIdentityFiles::default(),
        }
    }
}

/// How the page cache holds files it reads whole (`OSS_PAGE_CACHE_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileLimits {
    /// The most bytes of files held whole on the heap; 0 is the engine's default.
    pub heap_bytes: u64,
    /// The most bytes of spilled files open at once; 0 is the engine's default.
    pub spill_bytes: u64,
    /// Whether files may be demand-filled through `userfaultfd`.
    pub demand_paging: bool,
    /// The most bytes of ranged requests in flight at once; 0 is the engine's default.
    pub max_inflight_bytes: u64,
}

/// The node-local files a route node's connections to a stock cluster use
/// (`serverless.node.stock_*`), read when the node assembles.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StockIdentityFiles {
    /// `OSS_STOCK_CA_FILE`: PEM certificates trusted for an `https` origin,
    /// on every connection; unset, the bundled web roots.
    pub ca: Option<std::path::PathBuf>,
    /// `OSS_STOCK_SERVICE_CERT_FILE` and `OSS_STOCK_SERVICE_KEY_FILE`: the
    /// route node's client certificate chain and key (PEM), presented only
    /// on its own questions.
    pub cert_and_key: Option<(std::path::PathBuf, std::path::PathBuf)>,
    /// `OSS_STOCK_SERVICE_BASIC_FILE`: a file whose one line is
    /// `user:password`, sent as basic auth only with its own questions.
    pub basic: Option<std::path::PathBuf>,
}

impl StockIdentityFiles {
    /// The files `get` names.
    ///
    /// # Errors
    ///
    /// Only one of the certificate and its key set.
    pub fn read(get: &dyn Fn(&str) -> Option<String>) -> Result<Self, String> {
        let path = |key: &str| {
            get(key)
                .filter(|v| !v.is_empty())
                .map(std::path::PathBuf::from)
        };
        let cert_and_key = match (
            path("OSS_STOCK_SERVICE_CERT_FILE"),
            path("OSS_STOCK_SERVICE_KEY_FILE"),
        ) {
            (Some(cert), Some(key)) => Some((cert, key)),
            (None, None) => None,
            _ => {
                return Err(
                    "OSS_STOCK_SERVICE_CERT_FILE and OSS_STOCK_SERVICE_KEY_FILE are set together"
                        .to_owned(),
                );
            }
        };
        Ok(Self {
            ca: path("OSS_STOCK_CA_FILE"),
            cert_and_key,
            basic: path("OSS_STOCK_SERVICE_BASIC_FILE"),
        })
    }
}
