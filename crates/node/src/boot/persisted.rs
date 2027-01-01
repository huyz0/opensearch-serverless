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

mod moved;
pub mod node_settings;
pub use moved::moved;

/// The settings read once at start by their own key, that no environment
/// variable ever set.
#[must_use]
pub fn at_start() -> [&'static Setting; 11] {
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
        oss_writer::takeover::fanout::READ_FANOUT.setting(),
        crate::writer::merging::STOCK_OFF_LOCK.setting(),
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
        if is_awareness_list(name) {
            // Read from the register only: which node attribute is the zone.
            // ALLOC: one short value, at start.
            return held.value(name).map(str::to_owned);
        }
        match moved.iter().find(|(var, _)| *var == name) {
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
            None => match keys.iter().copied().find(|s| s.key == name) {
                Some(setting) => Some(
                    held.value(setting.key)
                        .filter(|v| setting.check(v).is_ok())
                        .map_or_else(|| default_text(setting.kind), str::to_owned),
                ),
                None => env(name),
            },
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
    out.extend(moved::membership::warnings(held));
    out.extend(derived_off(held));
    out.extend(raised_heap(held));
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
    } else if buckets_on(held) {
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

/// Whether the register turns buckets on (a node without the writer role
/// serves none).
#[cfg(feature = "writer")]
fn buckets_on(held: &dyn Source) -> bool {
    oss_writer::bucket::settings::ENABLED.get(held) == Ok(true)
}

/// Whether the register turns buckets on (a node without the writer role
/// serves none).
#[cfg(not(feature = "writer"))]
fn buckets_on(_held: &dyn Source) -> bool {
    false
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
/// name. A named deployment checks its seal or branch root at mount.
///
/// # Errors
///
/// The environment's own refusal, or a store that cannot be opened.
pub fn register(env: impl Fn(&str) -> Option<String>) -> Result<ClusterConfig, String> {
    Ok(mounted(env)?.register)
}

/// The cluster register a node reads at start, and what it was built over.
struct Mounted {
    register: ClusterConfig,
    /// Whether the node keeps the shards' registers on the state group (a
    /// node setting, so known before the register is read).
    shards: bool,
    store: Arc<dyn BlobStore>,
    base: String,
}

/// [`register`], with the object store and base it was built over.
fn mounted(env: impl Fn(&str) -> Option<String>) -> Result<Mounted, String> {
    let none = oss_format::ClusterSettings::default();
    let bootstrap = NodeConfig::from_lookup(over(&env, &none))?;
    let store: Arc<dyn BlobStore> = super::branch::mounted(&bootstrap)
        .map_err(|e| e.to_string())?
        .store;
    // Read before the node knows where its registers are: the object
    // store's, until a bootstrap value names another home.
    let registers = crate::meta_registers::MetaRegisters::default();
    let register = registers
        .cluster_config(Arc::clone(&store), &bootstrap.base)
        .map_err(|e| e.to_string())?;
    Ok(Mounted {
        register,
        shards: bootstrap.state_role.shards,
        store,
        base: bootstrap.base,
    })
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
    let Mounted {
        register,
        shards,
        store,
        base,
    } = mounted(&env)?;
    // ALLOC: one buffer at start; written, a control character takes six bytes.
    let mut buf = vec![0u8; 6 * MAX_CLUSTER_SETTINGS_BYTES];
    let read = register
        .read(&mut buf)
        .map_err(|e| format!("cluster settings: {e}"))?;
    let stored = read.settings.clone();
    // A new cluster where every index is `ebs` starts with the switches it
    // needs on; `keep_ebs_on` stores them once the formation is settled.
    let held = super::formation::EbsOnlyDefaults {
        held: &stored,
        shards,
    };
    if let Some(refusal) = crate::security_setting::knobs::stale_jwt_rules(&env) {
        return Err(refusal);
    }
    refusals(&env, &held)?;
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
    config.orphan_register_slice_budget = usize::try_from(
        oss_janitor::settings::ORPHAN_REGISTER_SLICE_BUDGET
            .get(&held)
            .map_err(|e| e.message)?,
    )
    .unwrap_or(0);
    config.janitor_checkpoints = oss_janitor::settings::CHECKPOINTS
        .get(&held)
        .map_err(|e| e.message)?;
    super::config::local_copy::needed_by(config.state_role.shards, config.quorum_log)?;
    let homes = super::formation::Homes {
        catalog_on_group: config.state_role.metadata,
        members_on_group: config.state_role.members,
        bucket_catalog: &|| super::formation::bucket_catalog(store.as_ref(), &base),
        bucket_members: &|| super::formation::bucket_members(store.as_ref(), &base),
        shards_on_group: config.state_role.shards,
        bucket_shards: &|| super::formation::bucket_shards(store.as_ref(), &base),
        stock: false,
    };
    super::formation::settle(&register, read, &homes, &mut buf)?;
    super::formation::keep_ebs_on(&register, config.state_role.shards, &stored, &mut buf)?;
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
