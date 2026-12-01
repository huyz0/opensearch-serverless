//! MCP servers as agents use them: the JSON-RPC messages of the streamable HTTP transport,
//! the answers read back (as JSON or as server-sent events), and the tools an agent takes from
//! a connector. No I/O: the caller sends the requests.

use std::collections::BTreeMap;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::credentials;
use crate::flow::text;
use crate::predict::Failure;

/// The protocol version a streamable HTTP session asks for.
pub const PROTOCOL_VERSION: &str = "2025-11-25";
/// The tool type of a streamable HTTP server's tools.
pub const HTTP_TOOL: &str = "McpStreamableHttpTool";
/// The tool type of an SSE server's tools.
pub const SSE_TOOL: &str = "McpSseTool";
/// A tool's description when its server gave none.
pub const HTTP_DESCRIPTION: &str = "A tool from MCP Streamable HTTP Server";

fn failure(status: u16, reason: &str) -> Failure {
    Failure {
        status,
        // ALLOC: error path; one short message.
        reason: reason.to_owned(),
    }
}

/// Whether `kind` is one of the MCP tool types.
#[must_use]
pub fn is_tool(kind: &str) -> bool {
    kind == HTTP_TOOL || kind == SSE_TOOL
}

/// Where a connector's MCP server is and what its requests carry.
#[derive(Debug, Clone)]
pub struct Server {
    /// The URL every message is posted to.
    pub url: String,
    /// The headers, credentials filled in.
    pub headers: Vec<(String, String)>,
}

/// `${credential.x}` then `${parameters.x}` filled in `value`; a name with no value stays.
fn filled(
    value: &str,
    creds: &BTreeMap<String, String>,
    params: Option<&Map<String, Value>>,
) -> String {
    let mut out = value.to_owned();
    for (k, v) in creds {
        out = out.replace(&format!("${{credential.{k}}}"), v);
    }
    if let Some(p) = params {
        for (k, v) in p {
            out = out.replace(&format!("${{parameters.{k}}}"), &text(v));
        }
    }
    out
}

/// `endpoint` resolved against `base`, as a URI reference is.
fn resolve(base: &str, endpoint: &str) -> String {
    if endpoint.contains("://") {
        return endpoint.to_owned();
    }
    let Some(scheme_end) = base.find("://").map(|i| i.saturating_add(3)) else {
        return endpoint.to_owned();
    };
    let rest = base.get(scheme_end..).unwrap_or_default();
    let host_end = rest
        .find('/')
        .map_or(base.len(), |i| scheme_end.saturating_add(i));
    if endpoint.starts_with('/') {
        return format!("{}{endpoint}", base.get(..host_end).unwrap_or(base));
    }
    let dir_end = base
        .get(host_end..)
        .and_then(|p| p.rfind('/'))
        .map_or(host_end, |i| host_end.saturating_add(i).saturating_add(1));
    if dir_end == host_end {
        return format!("{}/{endpoint}", base.get(..host_end).unwrap_or(base));
    }
    format!("{}{endpoint}", base.get(..dir_end).unwrap_or(base))
}

/// The server of a stored connector document, its credentials opened under `master_key`.
///
/// # Errors
/// The connector is not an MCP one (400), speaks SSE (501), or a credential does not open (500).
pub fn server(stored: &Map<String, Value>, master_key: &str) -> Result<Server, Failure> {
    match stored.get("protocol").and_then(Value::as_str) {
        Some("mcp_streamable_http") => {}
        Some("mcp_sse") => {
            return Err(failure(
                501,
                "MCP connectors over SSE are not served by this node yet",
            ));
        }
        _ => return Err(failure(400, "The connector is not an MCP connector")),
    }
    let mut creds = BTreeMap::new();
    if let Some(Value::Object(c)) = stored.get("credential") {
        for (k, v) in c {
            let sealed = v
                .as_str()
                .ok_or_else(|| failure(500, "a stored credential is not text"))?;
            let plain = credentials::open(master_key, sealed).map_err(|_| {
                failure(
                    500,
                    "a stored credential does not open under the master key",
                )
            })?;
            creds.insert(k.clone(), plain);
        }
    }
    let params = stored.get("parameters").and_then(Value::as_object);
    let base = stored
        .get("url")
        .and_then(Value::as_str)
        .filter(|u| !u.is_empty())
        .ok_or_else(|| failure(400, "The connector has no url"))?;
    let endpoint = params
        .and_then(|p| p.get("endpoint"))
        .map_or_else(|| "/mcp/".to_owned(), text);
    let headers = match stored.get("headers") {
        Some(Value::Object(h)) => h
            .iter()
            .map(|(k, v)| (k.clone(), filled(&text(v), &creds, params)))
            .collect(),
        _ => Vec::new(),
    };
    Ok(Server {
        url: resolve(base, &endpoint),
        headers,
    })
}

/// A JSON-RPC message; a request when `id` is given, else a notification.
#[must_use]
pub fn message(id: Option<&str>, method: &str, params: Option<Value>) -> Vec<u8> {
    let mut body = Map::new();
    body.insert("jsonrpc".into(), json!("2.0"));
    body.insert("method".into(), json!(method));
    if let Some(id) = id {
        body.insert("id".into(), json!(id));
    }
    if let Some(p) = params {
        body.insert("params".into(), p);
    }
    Value::Object(body).to_string().into_bytes()
}

/// The `initialize` request's parameters.
#[must_use]
pub fn initialize_params() -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {"roots": {"listChanged": false}},
        "clientInfo": {"name": "Java SDK MCP Client", "version": "0.15.0"},
    })
}

/// The data of each event of server-sent `body`.
fn events(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut data = String::new();
    for line in body.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            if !data.is_empty() {
                out.push(std::mem::take(&mut data));
            }
        } else if let Some(rest) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(rest.trim_start());
        }
    }
    if !data.is_empty() {
        out.push(data);
    }
    out
}

/// The `result` of the answer to request `id` in `body`: one JSON message, or the events of
/// a stream.
///
/// # Errors
/// The server's own error message, or why no answer was found.
pub fn reply(body: &str, id: &str) -> Result<Value, String> {
    let trimmed = body.trim_start();
    let message = if trimmed.starts_with('{') {
        serde_json::from_str::<Value>(trimmed).map_err(|e| e.to_string())?
    } else {
        events(body)
            .iter()
            .filter_map(|d| serde_json::from_str::<Value>(d).ok())
            .find(|m| m.get("id").and_then(Value::as_str) == Some(id))
            .ok_or_else(|| "MCP server sent no answer".to_owned())?
    };
    if let Some(Value::Object(e)) = message.get("error") {
        return Err(match e.get("message") {
            Some(Value::String(s)) => s.clone(),
            _ => Value::Object(e.clone()).to_string(),
        });
    }
    Ok(message.get("result").cloned().unwrap_or(Value::Null))
}

/// One tool of a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tool {
    /// Its name.
    pub name: String,
    /// What it does.
    pub description: String,
    /// Its input schema as JSON text.
    pub input_schema: String,
}

/// The tools a `tools/list` result names.
#[must_use]
pub fn tools(result: &Value) -> Vec<Tool> {
    let Some(Value::Array(list)) = result.get("tools") else {
        return Vec::new();
    };
    list.iter()
        .filter_map(Value::as_object)
        .map(|t| Tool {
            name: t.get("name").map(text).unwrap_or_else(|| "null".to_owned()),
            description: t
                .get("description")
                .filter(|d| !d.is_null())
                .map_or_else(|| HTTP_DESCRIPTION.to_owned(), text),
            input_schema: t
                .get("inputSchema")
                .filter(|s| !s.is_null())
                .map_or_else(|| "{}".to_owned(), Value::to_string),
        })
        .collect()
}

/// A tool as `GET connectors/{id}/tools` lists it.
#[must_use]
pub fn listing(tool: &Tool, kind: &str) -> Value {
    json!({
        "name": tool.name,
        "type": kind,
        "description": tool.description,
        "input_schema": tool.input_schema,
    })
}

/// The JSON of the content a `tools/call` result carries: each item without its `type`.
#[must_use]
pub fn call_content(result: &Value) -> String {
    let items: Vec<Value> = match result.get("content") {
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::Object(m) => Value::Object(
                    m.iter()
                        .filter(|(k, v)| k.as_str() != "type" && !v.is_null())
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                ),
                other => other.clone(),
            })
            .collect(),
        _ => Vec::new(),
    };
    Value::Array(items).to_string()
}

/// The arguments a model gave a tool: a JSON object.
///
/// # Errors
/// Text that is not JSON, in the words of the JSON parser stock uses.
pub fn arguments(input: &str) -> Result<Map<String, Value>, String> {
    match serde_json::from_str::<Value>(input) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(_) => Ok(Map::new()),
        Err(_) => {
            let token: String = input
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            let token = if token.is_empty() {
                input.trim()
            } else {
                &token
            };
            Err(format!(
                "Unrecognized token '{token}': was expecting (JSON String, Number, Array, Object or token 'null', 'true' or 'false')\n at [Source: REDACTED (`StreamReadFeature.INCLUDE_SOURCE_IN_LOCATION` disabled); byte offset: #UNKNOWN]"
            ))
        }
    }
}

/// One entry of an agent's `mcp_connectors`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entry {
    /// The connector.
    pub id: String,
    /// Regular expressions a tool's whole name must match one of; none keeps every tool.
    pub filters: Vec<String>,
    /// A description to give a tool, by its name.
    pub descriptions: BTreeMap<String, String>,
}

/// The entries of the `mcp_connectors` parameter `raw`; one with no `mcp_connector_id` is
/// skipped.
#[must_use]
pub fn entries(raw: &str) -> Vec<Entry> {
    let Ok(Value::Array(list)) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(Value::as_object)
        .filter_map(|e| {
            let id = e
                .get("mcp_connector_id")
                .filter(|v| !v.is_null())
                .map(text)?;
            let filters = match e.get("tool_filters") {
                Some(Value::Array(f)) => f.iter().map(text).collect(),
                _ => Vec::new(),
            };
            let mut descriptions = BTreeMap::new();
            if let Some(Value::Array(ds)) = e.get("tool_descriptions") {
                for d in ds.iter().filter_map(Value::as_object) {
                    for (k, v) in d {
                        if let Some(s) = v.as_str() {
                            descriptions.insert(k.clone(), s.to_owned());
                        }
                    }
                }
            }
            Some(Entry {
                id,
                filters,
                descriptions,
            })
        })
        .collect()
}

/// The tools of `entry` among `all`: those whose whole name a filter matches, described as
/// the entry says. A filter that is not a regular expression keeps none.
#[must_use]
pub fn select(all: Vec<Tool>, entry: &Entry) -> Vec<Tool> {
    let mut filters = Vec::new();
    for f in &entry.filters {
        match Regex::new(&format!(r"\A(?:{f})\z")) {
            Ok(r) => filters.push(r),
            Err(_) => return Vec::new(),
        }
    }
    all.into_iter()
        .filter(|t| filters.is_empty() || filters.iter().any(|r| r.is_match(&t.name)))
        .map(|mut t| {
            if let Some(d) = entry.descriptions.get(&t.name).filter(|d| !d.is_empty()) {
                t.description.clone_from(d);
            }
            t
        })
        .collect()
}

#[cfg(test)]
mod tests;
