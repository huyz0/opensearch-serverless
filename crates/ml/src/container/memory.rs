//! The working memories and sessions of a container: the documents a request becomes, how a
//! stored memory reads back, and what an update of one sets.

use serde_json::{Map, Value, json};

use super::{Refusal, illegal, present};
use crate::flow::text;

/// A working memory a request describes.
#[derive(Debug)]
pub struct Working {
    /// The document to store.
    pub doc: Map<String, Value>,
    /// Whether the request asked for inference.
    pub infer: bool,
}

/// An object's values as text: numbers as written, objects and arrays as their JSON, nulls left
/// out.
fn strings(v: Option<&Value>) -> Map<String, Value> {
    v.and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(_, x)| !x.is_null())
        .map(|(k, x)| {
            let t = if x.is_object() || x.is_array() {
                x.to_string()
            } else {
                text(x)
            };
            (k.clone(), Value::String(t))
        })
        .collect()
}

fn message(m: &Value) -> Result<Value, Refusal> {
    let fail = || illegal("Message must have role and content");
    let m = m.as_object().ok_or_else(fail)?;
    let role = present(m, "role").ok_or_else(fail)?;
    let content = present(m, "content")
        .and_then(Value::as_array)
        .ok_or_else(fail)?;
    Ok(json!({"role": text(role), "content": content}))
}

/// The working memory `body` describes, as it is stored, or stock's refusal.
///
/// # Errors
///
/// A message without a role or content, or a payload type that is neither conversational nor
/// data.
pub fn new_working(body: &Map<String, Value>, now: u64) -> Result<Working, Refusal> {
    let mut doc = Map::new();
    let mut messages = Vec::new();
    for m in body
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        messages.push(message(m)?);
    }
    if let Some(n) = body.get("message_id").and_then(Value::as_i64) {
        doc.insert("message_id".into(), n.into());
    }
    if body.contains_key("structured_data") {
        let data = body
            .get("structured_data")
            .filter(|d| d.is_object())
            .cloned()
            .unwrap_or_else(|| json!({}));
        doc.insert("structured_data".into(), data);
    }
    if let Some(b) = present(body, "binary_data") {
        doc.insert("binary_data".into(), Value::String(text(b)));
    }
    let namespace = strings(body.get("namespace"));
    for f in ["metadata", "tags"] {
        if body.contains_key(f) {
            doc.insert(f.to_owned(), Value::Object(strings(body.get(f))));
        }
    }
    let infer = body.get("infer").and_then(Value::as_bool).unwrap_or(false);
    let mut payload = "conversational".to_owned();
    if let Some(p) = present(body, "payload_type").map(text) {
        let lower = p.to_lowercase();
        if lower != "conversational" && lower != "data" {
            return Err(illegal(format!(
                "Invalid working memory type: {p}. Must be one of: CONVERSATIONAL, DATA"
            )));
        }
        payload = lower;
    }
    if let Some(c) = present(body, "checkpoint_id") {
        doc.insert("checkpoint_id".into(), Value::String(text(c)));
    }
    doc.insert("payload_type".into(), Value::String(payload));
    doc.insert("created_time".into(), now.into());
    doc.insert("last_updated_time".into(), now.into());
    doc.insert("infer".into(), Value::Bool(infer));
    if !namespace.is_empty() {
        doc.insert("namespace_size".into(), namespace.len().into());
        if let Some(s) = namespace.get("session_id") {
            doc.insert("session_id".into(), s.clone());
        }
        doc.insert("namespace".into(), Value::Object(namespace));
    }
    if !messages.is_empty() {
        doc.insert("messages".into(), Value::Array(messages));
    }
    Ok(Working { doc, infer })
}

/// A new session of `container` in `namespace`.
#[must_use]
pub fn new_session(container: &str, namespace: &Value, now: u64) -> Map<String, Value> {
    let mut doc = Map::new();
    doc.insert("created_time".into(), now.into());
    doc.insert("last_updated_time".into(), now.into());
    doc.insert("namespace".into(), namespace.clone());
    doc.insert("memory_container_id".into(), container.into());
    doc
}

/// A stored memory as a read shows it: its type's fields that are set.
///
/// # Errors
///
/// A stored message without a role or content.
pub fn memory_view(kind: &str, stored: &Map<String, Value>) -> Result<Value, Refusal> {
    let fields: Vec<&str> = match kind {
        "working" => vec![
            "memory_container_id",
            "payload_type",
            "messages",
            "binary_data",
            "structured_data",
            "namespace",
            "namespace_size",
            "infer",
            "metadata",
            "tags",
            "message_id",
            "checkpoint_id",
            "created_time",
            "last_updated_time",
        ],
        "sessions" => vec![
            "memory_container_id",
            "summary",
            "created_time",
            "last_updated_time",
            "metadata",
            "agents",
            "additional_info",
            "namespace",
        ],
        _ => stored.keys().map(String::as_str).collect(),
    };
    if kind == "working" {
        for m in stored
            .get("messages")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            message(m)?;
        }
    }
    Ok(Value::Object(
        fields
            .into_iter()
            .filter_map(|f| present(stored, f).map(|v| (f.to_owned(), v.clone())))
            .collect(),
    ))
}

/// The fields an update of a memory of `kind` sets, or stock's refusal.
///
/// # Errors
///
/// An empty body.
pub fn memory_update(
    kind: &str,
    body: &Map<String, Value>,
    now: u64,
) -> Result<Map<String, Value>, Refusal> {
    if body.is_empty() {
        return Err(illegal("Text cannot be null or empty"));
    }
    let allowed: [&str; 5] = if kind == "working" {
        [
            "tags",
            "metadata",
            "structured_data",
            "binary_data",
            "messages",
        ]
    } else {
        ["summary", "metadata", "agents", "additional_info", ""]
    };
    let mut fields = Map::new();
    for f in allowed {
        if let Some(v) = present(body, f) {
            fields.insert(f.to_owned(), v.clone());
        }
    }
    fields.insert("last_updated_time".into(), now.into());
    Ok(fields)
}
