//! Agentic memory's documents and checks, as stock's memory containers keep them: a container
//! names the indexes its memories live in; working memories and sessions are documents of those
//! indexes. No I/O: the routes in `oss-node` read and write the indexes.
//!
//! Containers with a language model or an embedding model, and the long-term and history
//! memories those make, are refused 501.

use serde_json::{Map, Value, json};

use crate::flow::text;

/// The system index holding the containers.
pub const CONTAINER: &str = ".plugins-ml-am-memory-container";
/// The memory types a path may name.
pub const TYPES: [&str; 4] = ["sessions", "working", "long-term", "history"];

const INVALID_PREFIX: [&str; 10] = [" ", "\"", "*", "\\", "<", "|", ",", ">", "/", "?"];

/// The create body of an index: one shard and `mappings`. Stock also asks for replicas on every
/// node; this node has no replicas to ask for.
fn index_body(mappings: &str) -> Value {
    let mut mappings: Value = serde_json::from_str(mappings).unwrap_or(Value::Null);
    if let Some(m) = mappings.as_object_mut() {
        // Stock's schema version marker: nothing here reads it.
        m.remove("_meta");
    }
    flat_to_object(&mut mappings);
    json!({"settings": {"index.number_of_shards": 1}, "mappings": mappings})
}

/// The mapping as this node can create it: every `flat_object` field an ordinary object (its
/// keys are indexed as the fields of an object), every `binary` a keyword that is only stored,
/// and every date `epoch_millis`, the only form
/// this node writes (stock's `strict_date_time||epoch_millis` is not a format it takes).
fn flat_to_object(v: &mut Value) {
    match v {
        Value::Object(m) => {
            if m.get("type").and_then(Value::as_str) == Some("flat_object") {
                m.insert("type".into(), Value::String("object".into()));
            }
            if m.get("type").and_then(Value::as_str) == Some("date") && m.contains_key("format") {
                m.insert("format".into(), Value::String("epoch_millis".into()));
            }
            if m.get("type").and_then(Value::as_str) == Some("binary") {
                m.insert("type".into(), Value::String("keyword".into()));
                m.insert("index".into(), Value::Bool(false));
                m.insert("doc_values".into(), Value::Bool(false));
            }
            m.values_mut().for_each(flat_to_object);
        }
        Value::Array(l) => l.iter_mut().for_each(flat_to_object),
        _ => {}
    }
}

/// The create body of the container index.
#[must_use]
pub fn container_index() -> Value {
    index_body(include_str!("container/container.json"))
}

/// The create body of an index of working memories.
#[must_use]
pub fn working_index() -> Value {
    index_body(include_str!("container/working.json"))
}

/// The create body of an index of sessions.
#[must_use]
pub fn sessions_index() -> Value {
    index_body(include_str!("container/sessions.json"))
}

/// A refusal: the status and exception type stock answers with, and its text.
#[derive(Debug, PartialEq, Eq)]
pub struct Refusal {
    /// The HTTP status.
    pub status: u16,
    /// The exception type.
    pub kind: &'static str,
    /// The reason.
    pub reason: String,
}

pub(super) fn illegal(reason: impl Into<String>) -> Refusal {
    Refusal {
        status: 400,
        kind: "illegal_argument_exception",
        reason: reason.into(),
    }
}

fn status(code: u16, reason: impl Into<String>) -> Refusal {
    Refusal {
        status: code,
        kind: "status_exception",
        reason: reason.into(),
    }
}

/// The index holding `kind` memories of a container with `configuration`.
#[must_use]
pub fn index_name(configuration: &Map<String, Value>, kind: &str) -> String {
    let prefix = configuration
        .get("index_prefix")
        .map_or_else(|| "default".to_owned(), text);
    let system = configuration.get("use_system_index") != Some(&Value::Bool(false));
    format!(
        "{}{prefix}-memory-{kind}",
        if system { ".plugins-ml-am-" } else { "" }
    )
}

/// Refuses a memory type a path names that is not one.
///
/// # Errors
///
/// Stock's text, listing the types.
pub fn check_type(kind: &str) -> Result<(), Refusal> {
    if TYPES.contains(&kind) {
        Ok(())
    } else {
        Err(illegal(format!(
            "Invalid memory type: {kind}. Must be one of: {}",
            TYPES.join(", ")
        )))
    }
}

/// Refuses strategies without both models; `current` holds the configuration they join.
fn strategies(
    given: &Map<String, Value>,
    current: Option<&Map<String, Value>>,
    namespaces: bool,
) -> Result<(), Refusal> {
    let Some(list) = given
        .get("strategies")
        .and_then(Value::as_array)
        .filter(|l| !l.is_empty())
    else {
        return Ok(());
    };
    for s in list.iter().filter_map(Value::as_object) {
        if let Some(t) = s.get("type").filter(|t| !t.is_null()) {
            let t = text(t);
            if !["SEMANTIC", "USER_PREFERENCE", "SUMMARY"].contains(&t.to_uppercase().as_str()) {
                return Err(illegal(format!(
                    "Invalid memory type: {t}. Must be SEMANTIC, USER_PREFERENCE, or SUMMARY"
                )));
            }
        }
    }
    if namespaces {
        for s in list {
            let ok = s
                .get("namespace")
                .and_then(Value::as_array)
                .is_some_and(|n| !n.is_empty());
            if !ok {
                return Err(illegal(
                    "Strategy namespace is required. Please provide a non-empty namespace array.",
                ));
            }
        }
    }
    let mut merged = current.cloned().unwrap_or_default();
    merged.extend(given.iter().map(|(k, v)| (k.clone(), v.clone())));
    let has = |k: &str| merged.get(k).is_some_and(|v| !v.is_null());
    let llm = has("llm_id");
    let embedding =
        has("embedding_model_id") && has("embedding_model_type") && has("embedding_dimension");
    if llm && embedding {
        return Ok(());
    }
    let missing = match (llm, embedding) {
        (false, false) => "LLM model and embedding model",
        (false, true) => "LLM model",
        _ => "embedding model (embedding_model_id, embedding_model_type, dimension)",
    };
    Err(illegal(format!(
        "Strategies require both an LLM model and embedding model to be configured. Missing: {missing}. Strategies use LLM for fact extraction and embedding model for semantic search."
    )))
}

pub(super) fn present<'a>(m: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    m.get(key).filter(|v| !v.is_null())
}

/// The container document a create stores, or stock's refusal. `model_exists` says whether a
/// model id is registered.
///
/// # Errors
///
/// A missing name, a bad prefix, strategies without models, a model that is not there, and the
/// models themselves, which are not served.
pub fn new_container(
    body: &Map<String, Value>,
    now: u64,
    model_exists: &mut dyn FnMut(&str) -> bool,
) -> Result<Map<String, Value>, Refusal> {
    let name = present(body, "name").ok_or_else(|| illegal("name is null"))?;
    let empty = Map::new();
    let given = body
        .get("configuration")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let prefix = present(given, "index_prefix")
        .map(text)
        .filter(|p| !p.trim().is_empty());
    if let Some(p) = &prefix
        && INVALID_PREFIX.iter().any(|bad| p.contains(bad))
    {
        {
            return Err(Refusal {
                status: 400,
                kind: "parse_exception",
                reason: format!(
                    "missing or invalid index prefix [{p}] must not contain the following characters [ , \", *, \\, <, |, ,, >, /, ?]"
                ),
            });
        }
    }
    strategies(given, None, false)?;
    let max_infer = given.get("max_infer_size").and_then(Value::as_i64);
    if max_infer.is_some_and(|n| n > 10) {
        return Err(illegal("Maximum infer size cannot exceed 10"));
    }
    let embedding_type = present(given, "embedding_model_type").map(text);
    if embedding_type.as_deref() == Some("TEXT_EMBEDDING")
        && present(given, "embedding_dimension").is_none()
    {
        return Err(illegal("Dimension is required for TEXT_EMBEDDING"));
    }
    if let Some(id) = present(given, "llm_id").map(text)
        && !model_exists(&id)
    {
        return Err(illegal(format!("LLM model with ID {id} not found")));
    }
    if let Some(id) = present(given, "embedding_model_id").map(text)
        && !model_exists(&id)
    {
        return Err(illegal(format!("Embedding model with ID {id} not found")));
    }
    let mut configuration = Map::new();
    configuration.insert(
        "index_prefix".into(),
        Value::String(prefix.unwrap_or_else(|| "default".to_owned())),
    );
    for f in [
        "llm_id",
        "embedding_model_id",
        "embedding_model_type",
        "embedding_dimension",
        "strategies",
        "index_settings",
        "retention_policy",
        "parameters",
    ] {
        if let Some(v) = present(given, f) {
            configuration.insert(f.to_owned(), v.clone());
        }
    }
    if let Some(n) = max_infer.filter(|n| *n > 0) {
        configuration.insert("max_infer_size".into(), n.into());
    }
    for f in ["disable_history", "disable_session"] {
        configuration.insert(
            f.to_owned(),
            Value::Bool(given.get(f) == Some(&Value::Bool(true))),
        );
    }
    configuration.insert(
        "use_system_index".into(),
        Value::Bool(given.get("use_system_index") != Some(&Value::Bool(false))),
    );
    if configuration.contains_key("llm_id") || configuration.contains_key("embedding_model_id") {
        return Err(status(
            501,
            "Memory containers with a language model or an embedding model are not supported",
        ));
    }
    let mut doc = Map::new();
    doc.insert("name".into(), Value::String(text(name)));
    if let Some(d) = present(body, "description") {
        doc.insert("description".into(), Value::String(text(d)));
    }
    doc.insert("created_time".into(), now.into());
    doc.insert("last_updated_time".into(), now.into());
    doc.insert("configuration".into(), Value::Object(configuration));
    if let Some(roles @ Value::Array(_)) = body.get("backend_roles") {
        doc.insert("backend_roles".into(), roles.clone());
    }
    Ok(doc)
}

/// The container as a read shows it: without its tenant and owner.
#[must_use]
pub fn container_view(stored: &Map<String, Value>) -> Value {
    let mut out = stored.clone();
    out.remove("tenant_id");
    out.remove("owner");
    Value::Object(out)
}

/// The fields an update of a container sets, or stock's refusal.
///
/// # Errors
///
/// A retention policy (the retention feature is off), strategies without models, or a strategy
/// without a namespace.
pub fn container_update(
    current: &Map<String, Value>,
    body: &Map<String, Value>,
    now: u64,
) -> Result<Map<String, Value>, Refusal> {
    let mut fields = Map::new();
    for f in ["name", "description"] {
        if let Some(v) = present(body, f) {
            fields.insert(f.to_owned(), Value::String(text(v)));
        }
    }
    if let Some(roles @ Value::Array(_)) = body.get("backend_roles") {
        fields.insert("backend_roles".into(), roles.clone());
    }
    if let Some(given) = body.get("configuration").and_then(Value::as_object) {
        if present(given, "retention_policy").is_some() {
            return Err(status(
                403,
                "Cannot set retention_policy: the memory retention feature is not enabled. To enable it, please update the cluster setting plugins.ml_commons.memory_retention_enabled",
            ));
        }
        let existing = current.get("configuration").and_then(Value::as_object);
        strategies(given, existing, true)?;
        let mut configuration = Map::new();
        for f in ["llm_id", "strategies"] {
            if let Some(v) = present(given, f) {
                configuration.insert(f.to_owned(), v.clone());
            }
        }
        if present(given, "llm_id").is_some() {
            configuration.insert(
                "max_infer_size".into(),
                given
                    .get("max_infer_size")
                    .cloned()
                    .unwrap_or_else(|| 5.into()),
            );
        }
        if !configuration.is_empty() {
            fields.insert("configuration".into(), Value::Object(configuration));
        }
    }
    fields.insert("last_updated_time".into(), now.into());
    Ok(fields)
}

mod memory;
pub use memory::{Working, memory_update, memory_view, new_session, new_working};

#[cfg(test)]
mod tests;
