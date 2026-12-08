//! The knobs that moved from the environment to the cluster register.
//!
//! A moved knob is read from the register once at start, or takes its
//! registered default; the environment variable it used to be is ignored and
//! named in a warning. The order is the register, then the default, with no
//! environment layer between them, so the register is the one place an
//! operator sets it. Everything else is still read from the environment, as
//! `opensearch.yml` is in stock: where the store is, who the node is, how
//! much memory it has.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_format::MAX_CLUSTER_SETTINGS_BYTES;
use oss_meta::ClusterConfig;
use oss_types::settings::{Kind, Setting, Source};
use oss_writer::publish::staging;

use super::config::NodeConfig;
use super::support::store_of;

/// Each moved environment variable and the setting that replaces it.
#[must_use]
pub fn moved() -> Vec<(&'static str, &'static Setting)> {
    // ALLOC: one entry a moved knob, at start.
    #[cfg_attr(not(feature = "coordinator"), allow(unused_mut))]
    let mut all = vec![
        ("OSS_AD", crate::ad_setting::AD_ENABLED.setting()),
        ("OSS_ISM", crate::ism_setting::ISM_ENABLED.setting()),
        ("OSS_ISM_HISTORY", crate::ism_setting::ISM_HISTORY.setting()),
        ("OSS_ML", crate::ml_setting::ML_ENABLED.setting()),
        (
            "OSS_SEARCH_PIPELINES",
            crate::search_pipelines_setting::SEARCH_PIPELINES_ENABLED.setting(),
        ),
        ("OSS_SQL", crate::sql_setting::SQL_ENABLED.setting()),
        ("OSS_PPL", crate::sql_setting::PPL_ENABLED.setting()),
        ("OSS_LTR", crate::ltr_setting::LTR_ENABLED.setting()),
        (
            "OSS_ASYNC_SEARCH",
            crate::async_search_setting::ASYNC_SEARCH_ENABLED.setting(),
        ),
        (
            "OSS_NOTIFICATIONS",
            crate::notifications_setting::NOTIFICATIONS_ENABLED.setting(),
        ),
        (
            "OSS_OBSERVABILITY",
            crate::observability_setting::OBSERVABILITY_ENABLED.setting(),
        ),
        (
            "OSS_REPORTS",
            crate::reports_setting::REPORTS_ENABLED.setting(),
        ),
        (
            "OSS_PLUGINS_GRPC",
            crate::plugins_grpc_setting::PLUGINS_GRPC_ENABLED.setting(),
        ),
        (
            "OSS_PLUGINS_NATIVE",
            crate::plugins_native_setting::NATIVE_ENABLED.setting(),
        ),
        (
            "OSS_JOBS_PLACEMENT",
            crate::jobs_setting::JOBS_PLACEMENT.setting(),
        ),
        (
            "OSS_JOBS_CLAIMERS",
            crate::jobs_setting::JOBS_CLAIMERS.setting(),
        ),
        (
            "OSS_TASKS_WAIT_MAX_SECS",
            crate::jobs_setting::TASKS_WAIT_MAX.setting(),
        ),
        (
            "OSS_TASKS_PER_OWNER_MAX",
            crate::jobs_setting::TASKS_PER_OWNER_MAX.setting(),
        ),
        (
            "OSS_LEASE_TTL_MS",
            oss_cluster::early_revoke::LEASE_TTL.setting(),
        ),
        (
            "OSS_LEASE_PEER_VIEW",
            oss_cluster::lease::PEER_VIEW.setting(),
        ),
        (
            "OSS_PAGE_CACHE_HEAP_BYTES",
            crate::page_cache_setting::HEAP_BYTES.setting(),
        ),
        (
            "OSS_PAGE_CACHE_SPILL_BYTES",
            crate::page_cache_setting::SPILL_BYTES.setting(),
        ),
        (
            "OSS_PAGE_CACHE_DEMAND_PAGING",
            crate::page_cache_setting::DEMAND_PAGING.setting(),
        ),
        (
            "OSS_SYSTEM_INDEX_PATTERNS",
            crate::security_setting::SYSTEM_INDICES.setting(),
        ),
        (
            "OSS_SEARCH_QUEUE_SIZE",
            crate::settings::search_admission::QUEUE_SIZE.setting(),
        ),
        (
            "OSS_SEARCH_TENANT_SHARE_PCT",
            crate::settings::search_admission::QUEUE_TENANT_SHARE_PCT.setting(),
        ),
        (
            "OSS_SEARCH_RESERVED_WORKERS",
            crate::settings::search_admission::QUEUE_RESERVED_WORKERS.setting(),
        ),
        (
            "OSS_SEARCH_QUEUE_WAIT_MS",
            crate::settings::search_admission::QUEUE_WAIT_MILLIS.setting(),
        ),
        (
            "OSS_SEARCH_SLOTS",
            crate::settings::search_admission::SLOTS.setting(),
        ),
        (
            "OSS_SEARCH_FAIR_SHARE_PCT",
            crate::settings::search_admission::SLOTS_FAIR_SHARE_PCT.setting(),
        ),
        (
            "OSS_SEARCH_WAIT_MS",
            crate::settings::search_admission::SLOTS_WAIT_MILLIS.setting(),
        ),
        (
            "OSS_SEARCH_MAX_WAITERS_PCT",
            crate::settings::search_admission::SLOTS_MAX_WAITERS_PCT.setting(),
        ),
        (
            "OSS_SEARCH_SHARD_ACTION",
            crate::settings::search_admission::SHARD_ACTION_ENABLED.setting(),
        ),
        (
            "OSS_SEARCH_SHARD_ACTION_MAX_LEASE_AGE_MILLIS",
            crate::settings::search_admission::SHARD_ACTION_MAX_LEASE_AGE_MILLIS.setting(),
        ),
        (
            "OSS_SEARCH_SHARD_ACTION_MAX_CONCURRENT",
            crate::settings::search_admission::SHARD_ACTION_MAX_CONCURRENT.setting(),
        ),
        (
            "OSS_LTR_MAX_WINDOW",
            crate::ltr_setting::LTR_MAX_WINDOW.setting(),
        ),
        (
            "OSS_LTR_CACHE_TTL",
            crate::ltr_setting::LTR_CACHE_TTL.setting(),
        ),
        (
            "OSS_LTR_CACHE_BYTES",
            crate::ltr_setting::LTR_CACHE_BYTES.setting(),
        ),
        (
            "OSS_SQL_SIZE_LIMIT",
            crate::sql_setting::SQL_SIZE_LIMIT.setting(),
        ),
        (
            "OSS_SQL_MAX_REQUEST_BYTES",
            crate::sql_setting::SQL_MAX_REQUEST_BYTES.setting(),
        ),
        (
            "OSS_SQL_MAX_BUCKETS",
            crate::sql_setting::SQL_MAX_BUCKETS.setting(),
        ),
        (
            "OSS_PLUGINS_NATIVE_STUCK_ACTION",
            crate::plugins_native_setting::NATIVE_STUCK_ACTION.setting(),
        ),
        (
            "OSS_PLUGINS_NATIVE_MAX_STUCK",
            crate::plugins_native_setting::NATIVE_MAX_STUCK.setting(),
        ),
        (
            "OSS_GEOSPATIAL_FIELDS",
            crate::geospatial_setting::GEOSPATIAL_INDEX_FIELDS.setting(),
        ),
        (
            "OSS_GEOSPATIAL_MAX_BUCKETS",
            crate::geospatial_setting::GEOSPATIAL_MAX_BUCKETS.setting(),
        ),
        ("OSS_WARM_ON_JOIN", crate::settings::warm::ON_JOIN.setting()),
        ("OSS_WARM_WIDTH", crate::settings::warm::WIDTH.setting()),
        (
            "OSS_WARM_MAX_SHARDS",
            crate::settings::warm::MAX_SHARDS.setting(),
        ),
        (
            "OSS_WARM_MAX_BYTES",
            crate::settings::warm::MAX_BYTES.setting(),
        ),
        (
            "OSS_WARM_MAX_CONCURRENT",
            crate::settings::warm::MAX_CONCURRENT.setting(),
        ),
        (
            "OSS_WARM_READY_PERCENT",
            crate::settings::warm::READY_PERCENT.setting(),
        ),
        (
            "OSS_WARM_MAX_WAIT_SECONDS",
            crate::settings::warm::MAX_WAIT_SECONDS.setting(),
        ),
        (
            "OSS_WARM_BYTES_PER_SECOND",
            crate::settings::warm::BYTES_PER_SECOND.setting(),
        ),
        (
            "OSS_WARM_PARALLEL_PEERS",
            crate::settings::warm::PARALLEL_PEERS.setting(),
        ),
        (
            "OSS_WARM_OPEN_PARALLEL",
            crate::settings::warm::OPEN_PARALLEL.setting(),
        ),
        (
            "OSS_WARM_SERVE_BYTES_PER_SECOND",
            crate::settings::warm::SERVE_BYTES_PER_SECOND.setting(),
        ),
        (
            "OSS_WARM_SERVE_ADAPTIVE",
            crate::settings::warm::SERVE_ADAPTIVE.setting(),
        ),
        (
            "OSS_SNAPSHOTS_ENABLED",
            crate::settings::snapshots::ENABLED.setting(),
        ),
        (
            "OSS_SNAPSHOTS_TAKE_ENABLED",
            crate::settings::snapshots::TAKE_ENABLED.setting(),
        ),
        (
            "OSS_SNAPSHOTS_TAKE_CAPTURE_ALIASES",
            crate::settings::snapshots::TAKE_CAPTURE_ALIASES.setting(),
        ),
        (
            "OSS_SNAPSHOTS_TAKE_PARTIAL_SHARDS",
            crate::settings::snapshots::TAKE_PARTIAL_SHARDS.setting(),
        ),
        (
            "OSS_SNAPSHOTS_TAKE_CAPTURE_GLOBAL_STATE",
            crate::settings::snapshots::TAKE_CAPTURE_GLOBAL_STATE.setting(),
        ),
        (
            "OSS_SNAPSHOTS_RESTORE_ENABLED",
            crate::settings::snapshots::RESTORE_ENABLED.setting(),
        ),
        (
            "OSS_SNAPSHOTS_RESTORE_BACKGROUND_ENABLED",
            crate::settings::snapshots::RESTORE_BACKGROUND_ENABLED.setting(),
        ),
        (
            "OSS_SNAPSHOTS_RESTORE_BACKGROUND_MAX",
            crate::settings::snapshots::RESTORE_BACKGROUND_MAX.setting(),
        ),
        (
            "OSS_SNAPSHOTS_RESTORE_BACKGROUND_GRACE_MILLIS",
            crate::settings::snapshots::RESTORE_BACKGROUND_GRACE_MILLIS.setting(),
        ),
        (
            "OSS_SNAPSHOTS_STOCK_ENABLED",
            crate::settings::snapshots::STOCK_ENABLED.setting(),
        ),
        (
            "OSS_STOCK_REPO_ROOTS",
            crate::settings::snapshots::STOCK_FS_ROOTS.setting(),
        ),
        (
            "OSS_STOCK_REPO_S3_ROOTS",
            crate::settings::snapshots::STOCK_S3_ROOTS.setting(),
        ),
        (
            "OSS_STOCK_RESTORE_FANOUT",
            crate::settings::snapshots::STOCK_RESTORE_FANOUT.setting(),
        ),
        (
            "OSS_SNAPSHOTS_STOCK_EXPORT_ENABLED",
            crate::settings::snapshots::STOCK_EXPORT_ENABLED.setting(),
        ),
        (
            "OSS_STOCK_EXPORT_FS_ROOTS",
            crate::settings::snapshots::STOCK_EXPORT_FS_ROOTS.setting(),
        ),
        (
            "OSS_STOCK_EXPORT_S3_ROOTS",
            crate::settings::snapshots::STOCK_EXPORT_S3_ROOTS.setting(),
        ),
        ("OSS_COMMIT_STAGING", staging::STAGING.setting()),
        ("OSS_COMMIT_LOGGED", staging::LOGGED.setting()),
        (
            "OSS_COMMIT_OPEN_FROM_LOGGED",
            staging::OPEN_FROM_LOGGED.setting(),
        ),
        // Read from the register while the node runs; the variable is not
        // read at all, and named here so a node that has it set says so.
        (
            "OSS_COMMIT_CHECKPOINT_MS",
            staging::CHECKPOINT_MILLIS.setting(),
        ),
    ];
    #[cfg(feature = "writer")]
    all.extend([
        (
            "OSS_WRITE_PIPELINE_DEPTH",
            crate::settings::write_pipeline::PIPELINE_DEPTH.setting(),
        ),
        (
            "OSS_WRITER_MERGE",
            crate::writer::merging::ENABLED.setting(),
        ),
        (
            "OSS_WRITER_MERGE_SEGMENTS_PER_TIER",
            crate::writer::merging::SEGMENTS_PER_TIER.setting(),
        ),
        (
            "OSS_WRITER_MERGE_AT_ONCE",
            crate::writer::merging::MAX_MERGE_AT_ONCE.setting(),
        ),
        (
            "OSS_WRITER_MERGE_MAX_SEGMENT_MB",
            crate::writer::merging::MAX_MERGED_SEGMENT_MB.setting(),
        ),
        (
            "OSS_WRITE_TARGET_MS",
            oss_writer::admission::settings::TARGET_MILLIS.setting(),
        ),
        (
            "OSS_WRITE_BUDGET_MS",
            oss_writer::admission::settings::BUDGET_MILLIS.setting(),
        ),
        (
            "OSS_WRITE_MIN_IN_FLIGHT",
            oss_writer::admission::settings::MIN_IN_FLIGHT.setting(),
        ),
        (
            "OSS_WRITE_MAX_IN_FLIGHT",
            oss_writer::admission::settings::MAX_IN_FLIGHT.setting(),
        ),
    ]);
    all.extend(crate::security_setting::knobs::moved());
    #[cfg(feature = "coordinator")]
    all.extend([
        ("OSS_KNN", crate::knn_setting::KNN_ENABLED.setting()),
        (
            "OSS_NESTED",
            crate::nested_setting::NESTED_ENABLED.setting(),
        ),
    ]);
    all
}

/// The environment, with each moved variable answered from `held` or, when
/// `held` does not set it or sets a value its setting refuses, by its default.
pub fn over<'a>(
    env: impl Fn(&str) -> Option<String> + 'a,
    held: &'a dyn Source,
) -> impl Fn(&str) -> Option<String> + 'a {
    let moved = moved();
    move |name| match moved.iter().find(|(var, _)| *var == name) {
        Some((_, setting)) => Some(
            held.value(setting.key)
                .filter(|v| setting.check(v).is_ok())
                .map_or_else(|| default_text(setting.kind), str::to_owned),
        ),
        None => env(name),
    }
}

/// A setting's default as the environment would spell it.
fn default_text(kind: Kind) -> String {
    // ALLOC: one short value a moved knob, at start.
    match kind {
        Kind::Bool { default } => default.to_string(),
        Kind::Int { default, .. } => default.to_string(),
        Kind::Long { default, .. } => default.to_string(),
        Kind::Str { default } | Kind::Choice { default, .. } => default.to_owned(),
    }
}

/// A warning for each moved variable `env` still sets, and for each moved
/// key `held` sets to a value its setting refuses.
#[must_use]
pub fn warnings(env: &dyn Fn(&str) -> Option<String>, held: &dyn Source) -> Vec<String> {
    // ALLOC: one line a warning, at start.
    let mut out = Vec::new();
    for (var, setting) in moved() {
        if env(var).is_some() {
            out.push(format!(
                "{var} is ignored: {} is a cluster setting now; set it with PUT /_cluster/settings",
                setting.key
            ));
        }
        if let Some(value) = held.value(setting.key)
            && let Err(e) = setting.check(value)
        {
            out.push(format!(
                "the cluster setting [{}] is ignored and its default used: {}",
                setting.key, e.message
            ));
        }
    }
    out.extend(derived_off(held));
    out.extend(raised_heap(held));
    out
}

/// A warning when the register's heap bound is under the 16 MiB floor the
/// page cache raises it to.
fn raised_heap(held: &dyn Source) -> Option<String> {
    let key = crate::page_cache_setting::HEAP_BYTES.setting().key;
    let bytes: u64 = held.value(key)?.parse().ok()?;
    (bytes != 0 && bytes < super::config::page_cache::MIN_HEAP_BYTES).then(|| {
        format!(
            "[{key}] is {bytes}, under the floor: the page cache uses {} instead",
            super::config::page_cache::MIN_HEAP_BYTES
        )
    })
}

/// A warning for each commit switch the register leaves on that is off
/// because the switch it works with is: logging only logs staged commits,
/// and opening only opens logged ones.
fn derived_off(held: &dyn Source) -> Vec<String> {
    let unmatched = staging::unmatched(held);
    // ALLOC: at most two lines, at start.
    let mut out = Vec::new();
    if unmatched.logged {
        out.push(format!(
            "[{}] is off: it logs staged commits only, and [{}] is false",
            staging::LOGGED.setting().key,
            staging::STAGING.setting().key
        ));
    }
    if unmatched.open {
        out.push(format!(
            "[{}] is off: it opens from logged commits only, and commits are not logged",
            staging::OPEN_FROM_LOGGED.setting().key
        ));
    }
    out
}

/// The cluster register of the store the bootstrap variables in `env`
/// name, opened without a request.
///
/// # Errors
///
/// The environment's own refusal, or a store that cannot be opened.
pub fn register(env: impl Fn(&str) -> Option<String>) -> Result<ClusterConfig, String> {
    let none = oss_format::ClusterSettings::default();
    let bootstrap = NodeConfig::from_lookup(over(&env, &none))?;
    let store: Arc<dyn BlobStore> = store_of(&bootstrap.store).map_err(|e| e.to_string())?;
    ClusterConfig::new(store, &bootstrap.base).map_err(|e| e.to_string())
}

/// The node's configuration: the environment for what stays there, and one
/// read of the cluster register for what moved. The warnings name what was
/// ignored.
///
/// # Errors
///
/// The environment's own refusal, or a store or register that cannot be
/// read: a node does not start on defaults the cluster may have turned off.
pub fn node_config(
    env: impl Fn(&str) -> Option<String>,
) -> Result<(NodeConfig, Vec<String>), String> {
    let register = register(&env)?;
    // ALLOC: one buffer at start; written, a control character takes six bytes.
    let mut buf = vec![0u8; 6 * MAX_CLUSTER_SETTINGS_BYTES];
    let held = register
        .read(&mut buf)
        .map_err(|e| format!("cluster settings: {e}"))?
        .settings;
    if let Some(refusal) = crate::security_setting::knobs::stale_jwt_rules(&env) {
        return Err(refusal);
    }
    let warned = warnings(&env, &held);
    let config = NodeConfig::from_lookup(over(&env, &held))
        .map_err(|e| crate::security_setting::knobs::name_settings(&e))?;
    Ok((config, warned))
}

#[cfg(test)]
#[path = "persisted_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "persisted_snapshot_tests.rs"]
mod snapshot_tests;

#[cfg(test)]
#[path = "persisted_more_tests.rs"]
mod more_tests;
