//! The create request a release makes of what Java holds of an index and
//! its settings record, and every reason a release of it is refused, found
//! before anything is blocked or copied (a dry run).

use oss_coordinator::indices::create::CreateRequest;
use oss_format::EngineCaps;

use super::java_index::JavaIndex;
use crate::create_settings::WRITE_LOG;

/// The marker a stock cluster stores for a `hybrid` index, as the stock
/// catalog sets it.
const HYBRID_MARKER: &str = "index.routing.allocation.require.oss_storage_hybrid";
/// The marker of an `ebs` index.
const EBS_MARKER: &str = "index.routing.allocation.require.oss_storage_ebs";
/// What every key of a settings record starts with.
const SERVERLESS_PREFIX: &str = "index.serverless.";
/// The keys of a settings record a release refuses by prefix: local
/// copies, and a shard mode, whose layout is not Java's shards.
const REFUSED_RECORD_PREFIXES: [&str; 2] =
    ["index.serverless.copies.", oss_format::ShardMode::SETTING];

/// The settings Java sets or keeps itself, which a create does not take:
/// counts and identity the release carries otherwise, placement and blocks.
const JAVA_OWN: [&str; 9] = [
    "index.creation_date",
    "index.number_of_shards",
    "index.number_of_replicas",
    "index.number_of_routing_shards",
    "index.provided_name",
    "index.uuid",
    "index.version.created",
    "index.version.upgraded",
    "index.auto_expand_replicas",
];
/// Java's own settings by prefix.
const JAVA_OWN_PREFIXES: [&str; 2] = ["index.routing.allocation.", "index.blocks."];
/// `index.replication.type` and the one value a release keeps the meaning of.
const REPLICATION: (&str, &str) = ("index.replication.type", "DOCUMENT");

/// The settings that name a pipeline: a pipeline may reroute a write.
const PIPELINES: [&str; 2] = ["index.default_pipeline", "index.final_pipeline"];
/// The index state management policy setting.
const ISM_POLICY: &str = "index.plugins.index_state_management.policy_id";

/// Every reason a release of an index is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused(pub Vec<String>);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0.join("; "))
    }
}

/// The create a release of `name` makes: Java's shard count, mapping and
/// settings, its routing count, and the settings record's
/// `index.serverless.*` keys.
///
/// # Errors
///
/// Every reason found: a dot name, an index not open, not `hybrid` (or
/// `ebs`, quorum-logged, with local copies or a shard mode), aliased,
/// naming a pipeline or an index state management policy, or a settings
/// record key outside `index.serverless.`.
pub fn plan(
    name: &str,
    java: &JavaIndex,
    record: &[(String, String)],
) -> Result<CreateRequest, Refused> {
    // ALLOC: the reasons of one refused release, a few short messages.
    let mut refused = Vec::new();
    if name.starts_with('.') {
        refused.push(format!("[{name}] is a dot name"));
    }
    if !java.open {
        refused.push(format!("[{name}] is not open"));
    }
    if java.setting(HYBRID_MARKER) != Some("true") || java.setting(EBS_MARKER).is_some() {
        refused.push(format!("[{name}] is not a hybrid index"));
    }
    if !java.aliases.is_empty() {
        refused.push(format!("[{name}] has aliases [{}]", java.aliases.join(",")));
    }
    for key in PIPELINES {
        if java
            .setting(key)
            .is_some_and(|p| !p.is_empty() && p != "_none")
        {
            refused.push(format!("[{name}] names a pipeline in [{key}]"));
        }
    }
    if java.setting(ISM_POLICY).is_some_and(|p| !p.is_empty()) {
        refused.push(format!("[{name}] has an index state management policy"));
    }
    refuse_record(name, record, &mut refused);
    if !refused.is_empty() {
        return Err(Refused(refused));
    }
    // ALLOC: the settings of one index, bounded by Java's answer.
    let mut settings: Vec<(String, Option<String>)> = java
        .settings
        .iter()
        .filter(|(key, value)| carried(key, value))
        .map(|(key, value)| (key.clone(), Some(value.clone())))
        .collect();
    if java.shards > 1 {
        settings.push((
            crate::create_settings::ROUTING_SHARDS.to_owned(),
            Some(java.routing_shards.to_string()),
        ));
    }
    settings.extend(record.iter().map(|(k, v)| (k.clone(), Some(v.clone()))));
    Ok(CreateRequest {
        shards: java.shards,
        explicit_shards: true,
        mapping: java.mapping.clone(),
        settings,
        aliases: Vec::new(),
    })
}

/// Whether a Java setting is carried into the create: not one Java keeps
/// itself, and not the default replication type.
fn carried(key: &str, value: &str) -> bool {
    !(JAVA_OWN.contains(&key)
        || JAVA_OWN_PREFIXES.iter().any(|p| key.starts_with(p))
        || (key == REPLICATION.0 && value == REPLICATION.1))
}

/// The reasons the settings record refuses a release.
fn refuse_record(name: &str, record: &[(String, String)], refused: &mut Vec<String>) {
    let caps = EngineCaps::of_settings(&as_object(record));
    if !caps.segments_in_bucket || caps.local_copies || caps.quorum_log {
        refused.push(format!(
            "[{name}]'s settings record names a storage mode other than hybrid"
        ));
    }
    for (key, value) in record {
        if !key.starts_with(SERVERLESS_PREFIX) {
            refused.push(format!("[{name}]'s settings record holds [{key}]"));
        } else if key == WRITE_LOG && value == "quorum" {
            refused.push(format!("[{name}] writes to the quorum log"));
        } else if REFUSED_RECORD_PREFIXES.iter().any(|p| key.starts_with(p)) {
            refused.push(format!("[{name}] sets [{key}]"));
        }
    }
}

/// The settings record as a JSON object of text values.
fn as_object(record: &[(String, String)]) -> Vec<u8> {
    // ALLOC: one small object, the size of the settings record.
    let mut out = String::from("{");
    for (at, (key, value)) in record.iter().enumerate() {
        if at > 0 {
            out.push(',');
        }
        oss_doc::mapping::json::write_str(&mut out, key);
        out.push(':');
        oss_doc::mapping::json::write_str(&mut out, value);
    }
    out.push('}');
    out.into_bytes()
}

#[cfg(test)]
#[path = "plan_tests.rs"]
mod tests;
