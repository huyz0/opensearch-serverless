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
use oss_types::settings::{Kind, Source};
use oss_writer::publish::staging;

use super::config::NodeConfig;

mod moved;
pub mod node_settings;
pub use moved::moved;

/// The environment, with each moved variable answered from `held` or, when
/// `held` does not set it or sets a value its setting refuses, by its default.
pub fn over<'a>(
    env: impl Fn(&str) -> Option<String> + 'a,
    held: &'a dyn Source,
) -> impl Fn(&str) -> Option<String> + 'a {
    let moved = moved();
    move |name| match moved.iter().find(|(var, _)| *var == name) {
        // Partitioned sources default to hand-back only when the register
        // has no explicit choice. Preserve absence through the lookup.
        Some(("OSS_HAND_BACK", setting)) => held
            .value(setting.key)
            .filter(|v| setting.check(v).is_ok())
            .map(str::to_owned),
        Some((var, setting)) => Some(moved::membership::vetted(
            var,
            held.value(setting.key)
                .filter(|v| setting.check(v).is_ok())
                .map_or_else(|| default_text(setting.kind), str::to_owned),
            held,
        )),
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
    out.extend(moved::membership::warnings(held));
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
/// name. A named deployment checks its seal or branch root at mount.
///
/// # Errors
///
/// The environment's own refusal, or a store that cannot be opened.
pub fn register(env: impl Fn(&str) -> Option<String>) -> Result<ClusterConfig, String> {
    let none = oss_format::ClusterSettings::default();
    let bootstrap = NodeConfig::from_lookup(over(&env, &none))?;
    let store: Arc<dyn BlobStore> = super::branch::mounted(&bootstrap)
        .map_err(|e| e.to_string())?
        .store;
    // Read before the node knows where its registers are: the object
    // store's, until a bootstrap value names another home.
    let registers = crate::meta_registers::MetaRegisters::default();
    (registers.cluster_config(store, &bootstrap.base)).map_err(|e| e.to_string())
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
    let mut warned = warnings(&env, &held);
    let mut config = NodeConfig::from_lookup(over(&env, &held))
        .map_err(|e| crate::security_setting::knobs::name_settings(&e))?;
    config.branch_drain_seconds = oss_janitor::settings::BRANCH_DRAIN_SECONDS
        .get(&held)
        .map_err(|e| e.message)?
        .unsigned_abs();
    // A bad value turns the stop drain off rather than stop the start: off
    // is how a node always stopped, and it costs no shard.
    let stop_drain = &crate::settings::lifecycle::STOP_DRAIN_MILLIS;
    config.stop_drain_millis = stop_drain
        .get(&held)
        .unwrap_or_else(|e| {
            warned.push(format!(
                "the cluster setting [{}] is ignored and its default used: {}",
                stop_drain.setting().key,
                e.message
            ));
            stop_drain.default()
        })
        .unsigned_abs()
        .into();
    // As the stop drain: a bad value takes the default rather than stop the start.
    let replay = &crate::settings::lifecycle::REPLAY_CAPACITY;
    let capacity = replay.get(&held).unwrap_or_else(|e| {
        warned.push(format!(
            "the cluster setting [{}] is ignored and its default used: {}",
            replay.setting().key,
            e.message
        ));
        replay.default()
    });
    config.replay_capacity = usize::try_from(capacity).unwrap_or(config.replay_capacity);
    config.janitor_checkpoints = oss_janitor::settings::CHECKPOINTS
        .get(&held)
        .map_err(|e| e.message)?;
    Ok((config, warned))
}

#[cfg(test)]
#[path = "persisted_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "persisted_knob_tests.rs"]
mod knob_tests;

#[cfg(test)]
#[path = "persisted_snapshot_tests.rs"]
mod snapshot_tests;

#[cfg(test)]
#[path = "persisted_plugin_tests.rs"]
mod plugin_tests;

#[cfg(test)]
#[path = "persisted_tenant_tests.rs"]
mod tenant_tests;

#[cfg(test)]
#[path = "persisted_membership_tests.rs"]
mod membership_tests;

#[cfg(test)]
#[path = "persisted_replay_tests.rs"]
mod replay_tests;
