//! Build node configuration from the supplied variable lookup.
use super::*;

impl NodeConfig {
    /// The configuration `get` names; a variable it does not know is unset.
    ///
    /// # Errors
    ///
    /// A message naming the variable that is missing or unusable.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let required = |key: &str| store::required(&get, key);
        let or = |key: &str, default: &str| {
            get(key)
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| default.to_owned())
        };
        let node_id = required("OSS_NODE_ID")?;
        let store = StoreChoice::read(&required)?;
        let (base, branch) = store::deployment(&get)?;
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
        let index_confirm_millis = meta_timing::confirm(&or)?;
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
            branch,
            branch_check_peer: get("OSS_BRANCH_CHECK_PEER").filter(|s| !s.is_empty()),
            branch_poll_millis: crate::boot::gateway::setting::CANCELLATION_POLL_MILLIS
                .default()
                .unsigned_abs(),
            branch_max_operations: usize::try_from(
                crate::boot::gateway::setting::GATEWAY_MAX_OPERATIONS.default(),
            )
            .unwrap_or(usize::MAX),
            branch_index_reuse_millis: crate::boot::gateway::setting::INDEX_CHECK_REUSE_MILLIS
                .default()
                .unsigned_abs(),
            branch_catalog: get("OSS_BRANCH_CATALOG").filter(|s| !s.is_empty()),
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
            branch_drain_seconds: 0,
            janitor_checkpoints: oss_janitor::settings::CHECKPOINTS.default(),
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
            write_pipeline_depth: bounded("OSS_WRITE_PIPELINE_DEPTH", "64", 1, 64)?,
            pinned_indexes,
            hand_off,
            hand_back,
            hand_back_explicit: get("OSS_HAND_BACK").is_some(),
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
