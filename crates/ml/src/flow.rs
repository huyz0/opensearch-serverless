//! What a `flow` agent does between its tools, as stock's flow runner does it: how a tool's
//! parameters are built from the answers before it and the request's, how a tool's answer is
//! passed on, and how the search tool reads its input. No I/O: the runner in `oss-node` calls
//! the tools.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

/// A parameter value as the agent's string parameters carry it: text as it is, an object or
/// a list as JSON with the characters gson escapes for HTML, anything else as its text.
#[must_use]
pub fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Object(_) | Value::Array(_) => gson(v),
        other => other.to_string(),
    }
}

/// `v` as JSON, with `< > & = '` escaped as `\uXXXX` as gson does by default.
#[must_use]
pub fn gson(v: &Value) -> String {
    v.to_string()
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('=', "\\u003d")
        .replace('\'', "\\u0027")
}

/// `s` as the inside of a JSON string, as the agent hands a tool's answer on.
#[must_use]
pub fn escape(s: &str) -> String {
    let quoted = Value::String(s.to_owned()).to_string();
    quoted
        .get(1..quoted.len().saturating_sub(1))
        .unwrap_or_default()
        .to_owned()
}

/// A tool's name: its `name`, or its type when it has none.
#[must_use]
pub fn tool_name(tool: &Map<String, Value>) -> String {
    match tool.get("name") {
        None | Some(Value::Null) => type_of(tool),
        Some(v) => text(v),
    }
}

/// A tool's type.
#[must_use]
pub fn type_of(tool: &Map<String, Value>) -> String {
    tool.get("type").map(text).unwrap_or_default()
}

/// The parameters a tool is run with: the answers before it (`shared`), its own configured
/// parameters, then the request's (`given`) over them; then every key that starts with the
/// tool's type or name and a dot is also given without that prefix, except an `.output`.
#[must_use]
pub fn tool_params(
    tool: &Map<String, Value>,
    shared: &BTreeMap<String, String>,
    given: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut params = shared.clone();
    if let Some(Value::Object(own)) = tool.get("parameters") {
        for (k, v) in own {
            params.insert(k.clone(), text(v));
        }
    }
    params.extend(given.iter().map(|(k, v)| (k.clone(), v.clone())));
    for prefix in [
        format!("{}.", type_of(tool)),
        format!("{}.", tool_name(tool)),
    ] {
        let found: Vec<(String, String)> = params
            .iter()
            .filter(|(k, _)| {
                k.starts_with(&prefix) && k.len() > prefix.len() && !k.ends_with(".output")
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (k, v) in found {
            if let Some(rest) = k.get(prefix.len()..) {
                params.insert(rest.to_owned(), v);
            }
        }
    }
    params
}

/// The JSON in `t`, or a bare word as the string it is (as gson reads leniently).
fn lenient(t: &str) -> Value {
    let t = t.trim();
    match serde_json::from_str::<Value>(&format!("{{\"v\":{t}}}")) {
        Ok(Value::Object(mut w)) => w.remove("v").unwrap_or(Value::Null),
        _ => Value::String(t.to_owned()),
    }
}

/// What the search tool is asked: `{"index": ..., "query": ...}` as text. Answers the index
/// expression and the search body, or stock's refusal text.
///
/// # Errors
///
/// The text stock answers with when the input is absent, not an object, or lacks a field.
pub fn search_input(input: Option<&str>) -> Result<(String, Value), String> {
    let parsed = match input {
        None => Value::Object(Map::new()),
        Some(t) => lenient(t),
    };
    let Value::Object(both) = parsed else {
        let kind = match parsed {
            Value::Array(_) => "JsonArray",
            Value::Null => "JsonNull",
            _ => "JsonPrimitive",
        };
        return Err(format!(
            "Invalid JSON format in input parameter. Expected valid JSON with 'index' and 'query' fields. Error: Expected a com.google.gson.JsonObject but was com.google.gson.{kind}; at path $"
        ));
    };
    let present = |k: &str| both.get(k).filter(|v| !v.is_null());
    let (index, query) = (present("index"), present("query"));
    let (Some(index), Some(query)) = (index, query) else {
        let missing = match (index.is_none(), query.is_none()) {
            (true, true) => "both 'index' and 'query'",
            (true, false) => "'index'",
            _ => "'query'",
        };
        return Err(format!(
            "SearchIndexTool's two parameters: index and query are required and should be in valid format. Missing: {missing}"
        ));
    };
    let body = match query {
        Value::String(s) => serde_json::from_str::<Value>(s)
            .ok()
            .filter(Value::is_object)
            .ok_or_else(|| {
                "ParsingException[Invalid query format]: the query is not a JSON object".to_owned()
            })?,
        other => other.clone(),
    };
    Ok((text(index), body))
}

/// The tokens a text costs: a quarter of its bytes, rounded up, as the agent's budget counts.
#[must_use]
pub fn tokens(text: &str) -> u64 {
    u64::try_from(text.len().div_ceil(4)).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests;
