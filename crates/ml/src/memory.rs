//! Conversational memory as stock stores it: a memory is one document of
//! `.plugins-ml-memory-meta`, a message (a turn, or a trace of the steps taken to answer
//! one) one document of `.plugins-ml-memory-message`. The checks, the documents written and
//! the views read back, in stock's field order. No I/O: the routes in `oss-node` store and
//! search what these build.

use serde_json::{Map, Value};

/// The default page size.
pub const DEFAULT_MAX: usize = 10;
/// The most a page may hold, as an index's result window.
pub const MAX_PAGE: usize = 1000;

/// Why a request was refused: a 400 `illegal_argument_exception` with this text.
#[derive(Debug, PartialEq, Eq)]
pub struct Refused(pub String);

fn refuse<T>(reason: impl Into<String>) -> Result<T, Refused> {
    Err(Refused(reason.into()))
}

/// A scalar as the request parser's `text()` reads it: text, a number or a boolean as text,
/// a missing or null value as nothing, an object or a list as nothing too.
fn text_of(v: Option<&Value>) -> Option<String> {
    match v {
        None | Some(Value::Null | Value::Object(_) | Value::Array(_)) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(other) => Some(other.to_string()),
    }
}

fn cast(v: &Value, wanted: &str) -> Refused {
    let have = if v.is_object() {
        "java.util.HashMap"
    } else if v.is_array() {
        "java.util.ArrayList"
    } else if v.is_string() {
        "java.lang.String"
    } else if v.is_boolean() {
        "java.lang.Boolean"
    } else {
        "java.lang.Integer"
    };
    Refused(format!(
        "class {have} cannot be cast to class {wanted} ({have} and {wanted} are in module java.base of loader 'bootstrap')"
    ))
}

fn put(m: &mut Map<String, Value>, key: &str, value: Option<Value>) {
    if let Some(v) = value.filter(|v| !v.is_null()) {
        m.insert(key.to_owned(), v);
    }
}

/// The document a create writes: times, then `application_type`, `additional_info` and `name`
/// when given.
///
/// # Errors
///
/// A field of the wrong type, with the text stock's cast failure has.
pub fn new_memory(body: &Map<String, Value>, now: &str) -> Result<Map<String, Value>, Refused> {
    let mut doc = Map::new();
    doc.insert("updated_time".into(), now.into());
    doc.insert("create_time".into(), now.into());
    for key in ["application_type", "name"] {
        match body.get(key) {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) => put(&mut doc, key, Some(Value::String(s.clone()))),
            Some(other) => return Err(cast(other, "java.lang.String")),
        }
    }
    match body.get("additional_info") {
        None | Some(Value::Null) => {}
        Some(v @ Value::Object(_)) => put(&mut doc, "additional_info", Some(v.clone())),
        Some(other) => return Err(cast(other, "java.util.Map")),
    }
    Ok(doc)
}

/// A memory as a read shows it.
#[must_use]
pub fn memory_view(id: &str, doc: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    out.insert("memory_id".into(), id.into());
    for key in ["create_time", "updated_time", "name"] {
        out.insert(key.into(), doc.get(key).cloned().unwrap_or(Value::Null));
    }
    for key in ["additional_info", "user"] {
        put(&mut out, key, doc.get(key).cloned());
    }
    Value::Object(out)
}

/// The fields an update of a memory sets: its `name`, `additional_info` merged into the stored
/// one, and the time.
#[must_use]
pub fn memory_update(
    stored: &Map<String, Value>,
    body: &Map<String, Value>,
    now: &str,
) -> Map<String, Value> {
    let mut fields = Map::new();
    put(&mut fields, "name", body.get("name").cloned());
    merge_info(&mut fields, stored, body);
    fields.insert("updated_time".into(), now.into());
    fields
}

fn merge_info(
    fields: &mut Map<String, Value>,
    stored: &Map<String, Value>,
    body: &Map<String, Value>,
) {
    if let Some(Value::Object(given)) = body.get("additional_info") {
        let mut merged = match stored.get("additional_info") {
            Some(Value::Object(old)) => old.clone(),
            _ => Map::new(),
        };
        merged.extend(given.iter().map(|(k, v)| (k.clone(), v.clone())));
        fields.insert("additional_info".into(), Value::Object(merged));
    }
}

/// The document an add-message writes, or stock's refusal. `trace_number` makes it a trace of
/// the message `parent_message_id`.
///
/// # Errors
///
/// A nested value where text is read, a `trace_number` that is not a whole number, or a body
/// that holds none of the content fields.
pub fn new_message(
    memory_id: &str,
    body: &Map<String, Value>,
    now: &str,
) -> Result<Map<String, Value>, Refused> {
    let nested = "Can't get text on a START_OBJECT at 1:1";
    if body.get("input").is_some_and(Value::is_object) {
        return refuse(nested);
    }
    let info = match body.get("additional_info") {
        Some(Value::Object(m)) => {
            let mut out = Map::new();
            for (k, v) in m {
                if v.is_object() || v.is_array() {
                    return refuse(nested);
                }
                out.insert(
                    k.clone(),
                    text_of(Some(v)).map_or(Value::Null, Value::String),
                );
            }
            Some(out)
        }
        _ => None,
    };
    let [input, template, response, origin] =
        ["input", "prompt_template", "response", "origin"].map(|k| text_of(body.get(k)));
    let trace = trace_number(body.get("trace_number"))?;
    let parent = text_of(body.get("parent_message_id"));
    let empty = |t: &Option<String>| t.as_deref().is_none_or(str::is_empty);
    if [&input, &template, &response, &origin]
        .into_iter()
        .all(empty)
        && info.as_ref().is_none_or(Map::is_empty)
    {
        return refuse(
            "At least one of the following parameters must be non-empty: input, prompt_template, response, origin, additional_info",
        );
    }
    let mut message = Map::new();
    message.insert("updated_time".into(), now.into());
    put(&mut message, "input", input.map(Value::String));
    message.insert("memory_id".into(), memory_id.into());
    message.insert(
        "trace_number".into(),
        trace.map_or(Value::Null, Value::from),
    );
    message.insert("create_time".into(), now.into());
    put(&mut message, "response", response.map(Value::String));
    message.insert(
        "parent_message_id".into(),
        match (trace, parent) {
            (Some(_), Some(p)) => Value::String(p),
            _ => Value::Null,
        },
    );
    put(&mut message, "prompt_template", template.map(Value::String));
    put(&mut message, "origin", origin.map(Value::String));
    put(&mut message, "additional_info", info.map(Value::Object));
    Ok(message)
}

fn trace_number(v: Option<&Value>) -> Result<Option<i64>, Refused> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(_)) => refuse("Integer value passed as String"),
        Some(Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                // Java's `intValue`: the low 32 bits.
                let b = i.to_le_bytes();
                let low = [0, 1, 2, 3].map(|k| b.get(k).copied().unwrap_or(0));
                return Ok(Some(i64::from(i32::from_le_bytes(low))));
            }
            let d = n.as_f64().unwrap_or(f64::NAN);
            if d.fract() != 0.0 || d > f64::from(i32::MAX) || d < f64::from(i32::MIN) {
                return refuse(format!(
                    "{n} cannot be converted to Integer without data loss"
                ));
            }
            Ok(format!("{d:.0}").parse::<i64>().ok())
        }
        Some(_) => Ok(None),
    }
}

/// A message as a read shows it; `steps` adds the trace fields.
#[must_use]
pub fn message_view(id: &str, doc: &Map<String, Value>, steps: bool) -> Value {
    let mut out = Map::new();
    out.insert(
        "memory_id".into(),
        doc.get("memory_id").cloned().unwrap_or(Value::Null),
    );
    out.insert("message_id".into(), id.into());
    for key in ["create_time", "updated_time"] {
        out.insert(key.into(), doc.get(key).cloned().unwrap_or(Value::Null));
    }
    for key in [
        "input",
        "prompt_template",
        "response",
        "origin",
        "additional_info",
    ] {
        put(&mut out, key, doc.get(key).cloned());
    }
    if steps {
        for key in ["parent_message_id", "trace_number"] {
            put(&mut out, key, doc.get(key).cloned());
        }
    }
    Value::Object(out)
}

/// The fields an update of a message sets: `response`, `additional_info` merged, the time.
#[must_use]
pub fn message_update(
    stored: &Map<String, Value>,
    body: &Map<String, Value>,
    now: &str,
) -> Map<String, Value> {
    let mut fields = Map::new();
    put(&mut fields, "response", body.get("response").cloned());
    merge_info(&mut fields, stored, body);
    fields.insert("updated_time".into(), now.into());
    fields
}

/// `max_results` and `next_token` as a page's size and offset.
///
/// # Errors
///
/// Text that is not a whole number, a size that is not positive or over [`MAX_PAGE`], and an
/// offset below zero.
pub fn paging(
    max_results: Option<&str>,
    next_token: Option<&str>,
    what: &str,
) -> Result<(usize, usize), Refused> {
    let number = |v: Option<&str>, otherwise: i64| -> Result<i64, Refused> {
        v.map_or(Ok(otherwise), |t| {
            t.parse::<i64>()
                .or_else(|_| refuse(format!("For input string: \"{t}\"")))
        })
    };
    let max = number(max_results, i64::try_from(DEFAULT_MAX).unwrap_or(10))?;
    let from = number(next_token, 0)?;
    if max <= 0 {
        return refuse(if what == "conversations" {
            "Can't list 0 or negative conversations".to_owned()
        } else {
            format!("The number of {what} to retrieve must be positive")
        });
    }
    if from < 0 {
        return refuse("The starting position must be nonnegative");
    }
    let max = usize::try_from(max).unwrap_or(usize::MAX);
    if max > MAX_PAGE {
        return refuse(format!("max_results can be at most {MAX_PAGE}"));
    }
    Ok((max, usize::try_from(from).unwrap_or(usize::MAX)))
}

/// A page of `items` under `key`, with `next_token` when the page is full.
#[must_use]
pub fn page(key: &str, items: Vec<Value>, max: usize, from: usize) -> Value {
    let full = items.len() == max;
    let mut out = Map::new();
    out.insert(key.into(), Value::Array(items));
    if full {
        out.insert("next_token".into(), Value::from(from.saturating_add(max)));
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests;
