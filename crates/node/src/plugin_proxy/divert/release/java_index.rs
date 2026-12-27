//! What Java holds of one index, read from
//! `GET /_cluster/state/metadata,blocks/<name>?flat_settings=true`: its
//! uuid, state, shard and routing counts, mapping, flat settings, aliases
//! and whether its write block (id 8) is applied.

use std::fmt::Write as _;

use oss_doc::mapping::json::{Json, parse};

/// The most of one index's metadata a look reads.
pub const METADATA_BYTES: u64 = 8 << 20;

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
/// field every index has.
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
    let routing_shards = match entry.get("routing_num_shards") {
        Some(Json::Num(n)) => n.parse().ok(),
        _ => None,
    }
    .unwrap_or(shards);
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
        .is_some();
    Ok(Some(JavaIndex {
        uuid,
        open,
        shards,
        routing_shards,
        mapping,
        settings,
        aliases,
        write_block,
    }))
}

/// Asks Java for `name`, with the client's `authorization`, through an
/// agent that answers every status: `None` when Java holds no such index.
///
/// # Errors
///
/// Java unreachable, refusing, or answering what [`read`] refuses.
pub fn look(
    agent: &ureq::Agent,
    origin: &str,
    name: &str,
    authorization: Option<&str>,
) -> Result<Option<JavaIndex>, String> {
    // ALLOC: one URL a look.
    let mut url = format!("{origin}/_cluster/state/metadata,blocks/");
    push_name(&mut url, name);
    url.push_str("?flat_settings=true");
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
    // ALLOC: one index's metadata, at most METADATA_BYTES, once a release step.
    let body = answer
        .body_mut()
        .with_config()
        .limit(METADATA_BYTES)
        .read_to_vec()
        .map_err(|e| format!("the stock cluster's state of [{name}]: {e}"))?;
    read(name, &body)
}

/// Appends `name` to `url`, escaping every byte but those an index name
/// keeps as written.
pub(crate) fn push_name(url: &mut String, name: &str) {
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+') {
            url.push(char::from(b));
        } else {
            let _ = write!(url, "%{b:02X}");
        }
    }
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

fn count(value: Option<&str>) -> Option<u32> {
    value?.trim().parse().ok().filter(|n| *n > 0)
}

#[cfg(test)]
#[path = "java_index_tests.rs"]
mod tests;
