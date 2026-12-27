//! What Java holds of one index, read from
//! `GET /_cluster/state/metadata,blocks/<name>?flat_settings=true`: its
//! uuid, state, shard and routing counts, mapping, flat settings, aliases
//! and whether its write block (id 8) is applied.

use oss_doc::mapping::json::{Json, parse};
use oss_mem::{MemoryBudget, Pool};

use super::super::names::push_name;

/// The most of one index's metadata a look reads.
pub const METADATA_BYTES: usize = 2 << 20;
/// What a look reserves for each byte it may read: the answer and the
/// tree it parses into.
const PARSED_PER_BYTE: usize = 4;

/// The id of the index write block (`index.blocks.write`).
const WRITE_BLOCK_ID: &str = "8";

/// One index as Java holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JavaIndex {
    /// `index.uuid`.
    pub uuid: String,
    /// Whether its state is `open`.
    pub open: bool,
    /// `index.number_of_shards`.
    pub shards: u32,
    /// `routing_num_shards`.
    pub routing_shards: u32,
    /// `mapping_version`, `settings_version` and `aliases_version`: a
    /// metadata change Java's write block lets through moves one.
    pub versions: [i64; 3],
    /// The mapping of its one type, as JSON, `None` when it has none.
    pub mapping: Option<String>,
    /// Every setting, flat, as text.
    pub settings: Vec<(String, String)>,
    /// The aliases naming it.
    pub aliases: Vec<String>,
    /// Whether the index write block is applied to it.
    pub write_block: bool,
}

impl JavaIndex {
    /// The setting `key`, `None` when unset.
    #[must_use]
    pub fn setting(&self, key: &str) -> Option<&str> {
        self.settings
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

/// `name` as Java's cluster state answer `body` holds it, `None` when it
/// holds no such index.
///
/// # Errors
///
/// An answer that is not a cluster state, or an index entry missing a
/// field every index has (the routing count of an index of more than one
/// shard included: guessing it would route documents to other shards).
pub fn read(name: &str, body: &[u8]) -> Result<Option<JavaIndex>, String> {
    let state = parse(body).map_err(|e| format!("the cluster state does not parse: {e}"))?;
    let Some(entry) = state
        .get("metadata")
        .and_then(|m| m.get("indices"))
        .and_then(|i| i.get(name))
    else {
        return Ok(None);
    };
    let settings = flat(entry.get("settings"));
    let setting = |key: &str| {
        settings
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    };
    let uuid = setting("index.uuid")
        .ok_or_else(|| format!("[{name}] has no index.uuid"))?
        .to_owned();
    let shards = count(setting("index.number_of_shards"))
        .ok_or_else(|| format!("[{name}] has no shard count"))?;
    let routing_shards = match number(entry.get("routing_num_shards")) {
        Some(n) => u32::try_from(n).map_err(|_| format!("[{name}] has no routing count"))?,
        None if shards == 1 => 1,
        None => return Err(format!("[{name}] has no routing count")),
    };
    let versions = ["mapping_version", "settings_version", "aliases_version"]
        .map(|key| number(entry.get(key)).unwrap_or(-1));
    let open = matches!(entry.get("state"), Some(Json::Str(s)) if s == "open");
    let mapping = match entry.get("mappings") {
        Some(Json::Obj(types)) => types.first().map(|(_, body)| body.to_json()),
        _ => None,
    };
    let aliases = match entry.get("aliases") {
        Some(Json::Arr(names)) => names.iter().filter_map(text).collect(),
        Some(Json::Obj(named)) => named.iter().map(|(k, _)| k.clone()).collect(),
        _ => Vec::new(),
    };
    let write_block = state
        .get("blocks")
        .and_then(|b| b.get("indices"))
        .and_then(|i| i.get(name))
        .and_then(|blocks| blocks.get(WRITE_BLOCK_ID))
        // A block still being verified, or whose verification failed,
        // carries a uuid; the applied one has none.
        .is_some_and(|block| block.get("uuid").is_none());
    Ok(Some(JavaIndex {
        uuid,
        open,
        shards,
        routing_shards,
        versions,
        mapping,
        settings,
        aliases,
        write_block,
    }))
}

/// Asks Java for `name`, with the client's `authorization`, through an
/// agent that answers every status: `None` when Java holds no such index.
/// The answer is filtered to that index, and what reading and parsing it
/// may take is reserved from `budget`'s request-body pool first.
///
/// # Errors
///
/// The pool full, Java unreachable, refusing, or answering what [`read`]
/// refuses.
pub fn look(
    agent: &ureq::Agent,
    origin: &str,
    name: &str,
    authorization: Option<&str>,
    budget: &MemoryBudget,
) -> Result<Option<JavaIndex>, String> {
    let _held = budget
        .try_reserve(
            Pool::RequestBodies,
            METADATA_BYTES.saturating_mul(PARSED_PER_BYTE),
        )
        .map_err(|e| format!("the state of [{name}] cannot be read now: {e}"))?;
    // ALLOC: one URL a look.
    let mut url = format!("{origin}/_cluster/state/metadata,blocks/");
    push_name(&mut url, name);
    url.push_str("?flat_settings=true&filter_path=metadata.indices.");
    push_name(&mut url, name);
    url.push_str(",blocks.indices.");
    push_name(&mut url, name);
    let mut get = agent.get(&url);
    if let Some(value) = authorization {
        get = get.header("authorization", value);
    }
    let mut answer = get
        .call()
        .map_err(|e| format!("the stock cluster's state of [{name}]: {e}"))?;
    match answer.status().as_u16() {
        200 => {}
        404 => return Ok(None),
        status => {
            return Err(format!(
                "the stock cluster answered {status} for the state of [{name}]"
            ));
        }
    }
    // ALLOC: one index's metadata, at most METADATA_BYTES, reserved above.
    let body = answer
        .body_mut()
        .with_config()
        .limit(u64::try_from(METADATA_BYTES).unwrap_or(u64::MAX))
        .read_to_vec()
        .map_err(|e| format!("the stock cluster's state of [{name}]: {e}"))?;
    read(name, &body)
}

/// The settings object's members as flat text, nested objects joined by
/// dots, lists as their JSON.
fn flat(settings: Option<&Json>) -> Vec<(String, String)> {
    // ALLOC: one entry a setting of one index.
    let mut out = Vec::new();
    if let Some(Json::Obj(members)) = settings {
        walk(members, "", &mut out);
    }
    out
}

fn walk(members: &[(String, Json)], prefix: &str, out: &mut Vec<(String, String)>) {
    for (key, value) in members {
        // ALLOC: one key a setting.
        let key = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        match value {
            Json::Obj(inner) => walk(inner, &key, out),
            Json::Str(s) => out.push((key, s.clone())),
            Json::Num(n) => out.push((key, n.clone())),
            Json::Bool(b) => out.push((key, b.to_string())),
            Json::Null => {}
            Json::Arr(_) => out.push((key, value.to_json())),
        }
    }
}

fn text(value: &Json) -> Option<String> {
    match value {
        Json::Str(s) => Some(s.clone()),
        _ => None,
    }
}

fn number(value: Option<&Json>) -> Option<i64> {
    match value {
        Some(Json::Num(n)) => n.parse().ok(),
        _ => None,
    }
}

fn count(value: Option<&str>) -> Option<u32> {
    value?.trim().parse().ok().filter(|n| *n > 0)
}

#[cfg(test)]
#[path = "java_index_tests.rs"]
mod tests;
