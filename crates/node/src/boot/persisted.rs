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
        ("OSS_COMMIT_STAGING", staging::STAGING.setting()),
        ("OSS_COMMIT_LOGGED", staging::LOGGED.setting()),
        (
            "OSS_COMMIT_OPEN_FROM_LOGGED",
            staging::OPEN_FROM_LOGGED.setting(),
        ),
        (
            "OSS_EBS_COPY_CONFIRM",
            crate::copies_setting::HOLDER_ENABLED.setting(),
        ),
        (
            "OSS_EBS_COPY_CONFIRM_WORKERS",
            crate::copies_setting::CONFIRM_WORKERS.setting(),
        ),
        (
            "OSS_EBS_COPY_CONFIRM_QUEUE",
            crate::copies_setting::CONFIRM_QUEUE.setting(),
        ),
        // Read at start, then followed while the node runs (the mode only
        // once the writer started with it on).
        (
            "OSS_EBS_PUBLISH_AFTER_COPIES",
            crate::copies_setting::PUBLISH_GATE.setting(),
        ),
        (
            "OSS_EBS_MIN_COPIES",
            crate::copies_setting::MIN_COPIES.setting(),
        ),
        (
            "OSS_EBS_MIN_ZONES",
            crate::copies_setting::MIN_ZONES.setting(),
        ),
        (
            "OSS_EBS_COPY_DEADLINE_MILLIS",
            crate::copies_setting::CONFIRM_TIMEOUT_MILLIS.setting(),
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
        // Read from the register while the node runs; the variable is not
        // read at all, and named here so a node that has it set says so.
        (
            "OSS_COMMIT_CHECKPOINT_MS",
            staging::CHECKPOINT_MILLIS.setting(),
        ),
    ];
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

/// The settings read once at start by their own key, that no environment
/// variable ever set.
#[must_use]
pub fn at_start() -> [&'static Setting; 9] {
    use crate::quorum_log_setting as quorum;
    [
        crate::copies_setting::PEER_READ_WORKERS.setting(),
        crate::copies_setting::PEER_READ_QUEUE.setting(),
        crate::copies_setting::CONFIRM_BULK_WORKERS.setting(),
        crate::copies_setting::CONFIRM_BULK_QUEUE.setting(),
        quorum::REPLICA_ENABLED.setting(),
        quorum::REPLICA_WORKERS.setting(),
        quorum::REPLICA_QUEUE.setting(),
        quorum::REPLICA_MAX_BYTES.setting(),
        quorum::ENABLED.setting(),
    ]
}

/// Whether `name` is the awareness attribute list or one entry of its
/// array form.
fn is_awareness_list(name: &str) -> bool {
    let list = oss_cluster::zones::AWARENESS_ATTRIBUTES;
    name.strip_prefix(list).is_some_and(|rest| {
        rest.is_empty()
            || rest
                .strip_prefix('.')
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// The environment, with each moved variable, and each [`at_start`] key,
/// answered from `held` or, when `held` does not set it or sets a value its
/// setting refuses, by its default.
pub fn over<'a>(
    env: impl Fn(&str) -> Option<String> + 'a,
    held: &'a dyn Source,
) -> impl Fn(&str) -> Option<String> + 'a {
    let moved = moved();
    let keys = at_start();
    move |name| {
        let setting = moved
            .iter()
            .find(|(var, _)| *var == name)
            .map(|(_, setting)| *setting)
            .or_else(|| keys.iter().copied().find(|s| s.key == name));
        if is_awareness_list(name) {
            // Read from the register only: which node attribute is the zone.
            // ALLOC: one short value, at start.
            return held.value(name).map(str::to_owned);
        }
        match setting {
            Some(setting) => Some(
                held.value(setting.key)
                    .filter(|v| setting.check(v).is_ok())
                    .map_or_else(|| default_text(setting.kind), str::to_owned),
            ),
            None => env(name),
        }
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
    for setting in at_start() {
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
    out.extend(holder_off(env, held));
    out.extend(replica_off(env, held));
    if env("OSS_LOCAL_COPY_BYTES_PER_SECOND").is_some() {
        out.push(format!(
            "OSS_LOCAL_COPY_BYTES_PER_SECOND is ignored: {} and {} are cluster settings now; set them with PUT /_cluster/settings",
            crate::copy_tuning::RECOVERY_RATE,
            crate::copy_tuning::REPLICATION_RATE
        ));
    }
    out
}

/// A warning when the register turns the holder on and this node holds
/// for nobody: it keeps no local copies, or it serves buckets.
fn holder_off(env: &dyn Fn(&str) -> Option<String>, held: &dyn Source) -> Option<String> {
    let key = crate::copies_setting::HOLDER_ENABLED;
    if key.get(held) != Ok(true) {
        return None;
    }
    let why = if env("OSS_LOCAL_COPY_DIR").is_none_or(|d| d.is_empty()) {
        "it keeps no local copies (OSS_LOCAL_COPY_DIR)"
    } else if env("OSS_BUCKETS_ENABLED").as_deref() == Some("true") {
        "it serves buckets, whose copies a drain cannot evacuate yet"
    } else {
        return None;
    };
    // ALLOC: one line, at start.
    Some(format!(
        "[{}] is on, but this node confirms no copies: {why}",
        key.setting().key
    ))
}

/// A warning when the register turns the quorum log replica on and this
/// node has no local copy directory to keep its journal in.
fn replica_off(env: &dyn Fn(&str) -> Option<String>, held: &dyn Source) -> Option<String> {
    use crate::quorum_log_setting::{ENABLED, REPLICA_ENABLED as key};
    if ENABLED.get(held) == Ok(true) && key.get(held) != Ok(true) {
        // ALLOC: one line, at start.
        return Some(format!(
            "[{}] is on, but this node writes no quorum log: [{}] is off, and the writer's own copy is its replica",
            ENABLED.setting().key,
            key.setting().key
        ));
    }
    if key.get(held) != Ok(true) || env("OSS_LOCAL_COPY_DIR").is_some_and(|d| !d.is_empty()) {
        return None;
    }
    // ALLOC: one line, at start.
    Some(format!(
        "[{}] is on, but this node keeps no quorum log replica: it has no local copy directory (OSS_LOCAL_COPY_DIR)",
        key.setting().key
    ))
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

/// Refuses to start a node whose environment asks for a stronger guarantee
/// than the register gives: `OSS_EBS_PUBLISH_AFTER_COPIES=enforce` with a
/// register that does not say `enforce` would silently publish commits with
/// fewer copies after an upgrade.
///
/// # Errors
///
/// What the operator must set.
pub fn refusals(env: &dyn Fn(&str) -> Option<String>, held: &dyn Source) -> Result<(), String> {
    let gate = crate::copies_setting::PUBLISH_GATE;
    if env("OSS_EBS_PUBLISH_AFTER_COPIES").as_deref() == Some("enforce")
        && gate.get(held).ok() != Some("enforce")
    {
        return Err(format!(
            "OSS_EBS_PUBLISH_AFTER_COPIES=enforce, but the cluster setting [{}] is not enforce: \
             set it with PUT /_cluster/settings before this node starts. To start a lone node \
             first, unset the variable, start, PUT enforce and restart; until then this writer \
             publishes ungated",
            gate.setting().key
        ));
    }
    Ok(())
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
    refusals(&env, &held)?;
    let warned = warnings(&env, &held);
    let config = NodeConfig::from_lookup(over(&env, &held))?;
    Ok((config, warned))
}

#[cfg(test)]
#[path = "persisted_tests.rs"]
mod tests;
