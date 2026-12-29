//! A node's configuration, read from named variables.
//!
//! The lookup is a function, so a test supplies variables without the process environment.

use std::net::SocketAddr;

use crate::tail_overlay::REFRESH_VISIBILITY;

mod activation;
pub(crate) mod apply;
pub(super) mod authoring;
pub(super) mod commits;
pub(super) mod copy_gate;
pub(super) mod edge;
pub(super) mod geo;
pub(super) mod local_copy;
pub(super) mod ltr;
pub(crate) mod membership;
pub(super) mod ml;
mod orphans;
mod packs;
pub(super) mod page_cache;
pub(super) mod plugin_policy;
pub(super) mod plugins;
mod reader_ramp;
pub(super) mod replication;
pub(super) mod roles;
pub(super) mod search_queue;
pub(super) mod search_slots;
pub(crate) mod snapshots;
pub(super) mod sql;
mod store;
mod store_debug;
mod tenant;
pub(crate) mod write_limit;

pub use store::StoreChoice;

/// The smallest memory total the pools' shares make workable.
pub const MIN_MEMORY_BYTES: usize = 512 << 20;
/// The share of the memory total, in percent, a node's query pool takes.
pub(crate) const QUERY_PERCENT: usize = 15;

/// `OSS_MEMORY_BYTES` read: 1 GiB when unset.
///
/// # Errors
///
/// A value that is not a number, or below [`MIN_MEMORY_BYTES`].
pub(crate) fn memory_bytes(set: Option<&str>) -> Result<usize, String> {
    let memory_bytes: usize = match set {
        Some(text) => text
            .trim()
            .parse()
            .map_err(|e| format!("OSS_MEMORY_BYTES: {e}"))?,
        None => 1 << 30,
    };
    if memory_bytes < MIN_MEMORY_BYTES {
        return Err(format!(
            "OSS_MEMORY_BYTES [{memory_bytes}] is below the {MIN_MEMORY_BYTES} the pools need"
        ));
    }
    Ok(memory_bytes)
}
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
    /// Named writable deployment to mount instead of a direct base.
    pub branch: Option<String>,
    /// Object prefix of the live source deployment.
    pub branch_catalog: Option<String>,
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
    /// `serverless.lease.peer_view`: take the fleet view from a peer that read the store lately. On by default.
    pub lease_peer_view: bool,
    /// How long a writer trusts an index it read before confirming it by the change stripes; zero reads every lookup.
    pub index_confirm_millis: u64,
    /// How often the janitor sweeps and the dead-log pass runs; also the first wait before a dead node's log is tried again.
    pub janitor_every_millis: u64,
    /// `serverless.janitor.dry_run`: count what the janitor would delete and delete nothing. Off by default.
    pub janitor_dry_run: bool,
    /// Guard standalone shard checkpoint slots during reclamation.
    pub janitor_checkpoints: bool,
    /// Enforced upper bound for outstanding branch operations after grant expiry.
    pub branch_drain_seconds: u64,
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
    /// `serverless.search.commit_push.enabled`: push a published commit to the shard's other readers; off by default with the tail overlay on.
    pub commit_push: bool,
    /// `serverless.activation.give_back_after_millis`; 0 never gives back.
    pub give_back_after_millis: u64,
    /// `OSS_RETIRE_TIMEOUT_MS`: how long a stopping node spends publishing shards and giving heads back; 0 skips it.
    pub retire_timeout_millis: u64,
    /// `serverless.lifecycle.stop_drain_millis`: how long a node told to stop
    /// drains before it retires; 0 retires at once.
    pub stop_drain_millis: u64,
    /// `serverless.transport.replay_capacity`: the most signed request
    /// nonces the transport remembers for one window.
    pub replay_capacity: usize,
    /// `serverless.activation.max_shards`; 0 is no cap.
    pub max_shards: usize,
    /// `serverless.activation.evict_after_millis`; 0 never evicts.
    pub evict_after_millis: u64,
    /// `serverless.activation.evict_headroom_percent`.
    pub evict_headroom_percent: u64,
    /// `OSS_WRITE_PIPELINE_DEPTH`: write groups of one shard that wait on the log together.
    pub write_pipeline_depth: u64,
    /// `serverless.writer.restore.read_fanout`: reads a node's writer restores have in flight at once, 1 to 64, read from the register at start.
    pub restore_read_fanout: u64,
    /// `serverless.activation.pinned_indexes`, split at commas.
    pub pinned_indexes: Vec<String>,
    /// `serverless.activation.hand_off.enabled`.
    pub hand_off: bool,
    /// `serverless.placement.hand_back.enabled`.
    pub hand_back: bool,
    /// Whether placement hand-back was explicitly configured.
    pub hand_back_explicit: bool,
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
    /// The node-local files a route node's connections to a stock cluster
    /// use.
    pub stock_identity: crate::assemble::StockIdentityFiles,
    /// `OSS_PAGE_CACHE_DIR` and `OSS_PAGE_CACHE_BYTES`: a disk tier for the page cache.
    pub page_cache: Option<page_cache::DiskCache>,
    /// `OSS_LOCAL_COPY_*`: local copies of the shards this node opens; none is off.
    pub local_copy: Option<crate::local_copy::Settings>,
    /// The lane serving peers' reads of the local copies; none without them.
    pub peer_reads: Option<crate::local_copy::ConfirmLane>,
    /// The quorum log replica this node runs (none without local copies).
    pub quorum_log: Option<crate::quorum_log_setting::QuorumConfig>,
    /// The state role's replica (`serverless.state.*`); none when off.
    pub state_role: local_copy::state_role::StateSection,
    /// Stock's `node.attr.zone` (legacy `OSS_NODE_ATTR_ZONE`): the zone the lease names.
    pub zone: Option<String>,
    /// `OSS_EBS_PUBLISH_AFTER_COPIES` and its rule: the writer's copy gate; none is off.
    pub publish_after_copies: Option<copy_gate::PublishAfterCopies>,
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
    /// `serverless.janitor.orphan_register_slice_budget`: registers a slice of
    /// the walk over the state group judges; 0 is off. Read from the
    /// cluster register only.
    pub orphan_register_slice_budget: usize,
    /// `serverless.takeover.proactive.enabled`: take a dead node's named shards early.
    pub proactive_takeover: bool,
    /// `serverless.lease.early_revoke` (`OSS_LEASE_EARLY_REVOKE`).
    pub early_revoke: bool,
    /// `OSS_DEAD_LEASE_BACKOFF` (off): a node that cannot reap reads a dead lease less often.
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
    /// The read fan-out every writer restore of this node shares.
    #[must_use]
    pub fn read_fanout(&self) -> std::sync::Arc<oss_writer::takeover::fanout::ReadFanout> {
        let fanout = usize::try_from(self.restore_read_fanout).unwrap_or(1);
        std::sync::Arc::new(oss_writer::takeover::fanout::ReadFanout::new(fanout))
    }
}

mod budget;
mod lease_timing;
mod lookup;
pub(crate) mod meta_timing;
#[cfg(test)]
mod tests;
