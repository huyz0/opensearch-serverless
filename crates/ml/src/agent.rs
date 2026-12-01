//! An agent's definition as stock registers and updates it: the fields `MLAgent` reads,
//! checked in the order its parser and constructor check them, and the document stored.
//! No I/O: the registry in `oss-node` stores what these return.

use serde_json::{Map, Value};

/// The agent types a registration may name.
const TYPES: [&str; 6] = [
    "flow",
    "conversational",
    "conversational_flow",
    "conversational_v2",
    "plan_execute_and_reflect",
    "ag_ui",
];
/// The longest agent name.
const MAX_NAME: usize = 128;

/// Why a definition was refused.
#[derive(Debug, PartialEq, Eq)]
pub enum AgentError {
    /// The caller's mistake: a 400 `illegal_argument_exception`.
    Bad(String),
    /// A refusal stock answers 500 `status_exception`, kept for the same text.
    Server(String),
}

fn bad<T>(reason: &str) -> Result<T, AgentError> {
    Err(AgentError::Bad(reason.to_owned()))
}

/// The parser's name for the token a value starts with.
fn token(v: &Value) -> &'static str {
    match v {
        Value::Null => "VALUE_NULL",
        Value::Bool(true) => "VALUE_TRUE",
        Value::Bool(false) => "VALUE_FALSE",
        Value::Number(_) => "VALUE_NUMBER",
        Value::String(_) => "VALUE_STRING",
        Value::Array(_) => "START_ARRAY",
        Value::Object(_) => "START_OBJECT",
    }
}

/// Refuses `key` when it is present, not null and not the `wanted` token.
fn expect(body: &Map<String, Value>, key: &str, wanted: &str) -> Result<(), AgentError> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(()),
        Some(v) if token(v) == wanted => Ok(()),
        Some(v) => Err(AgentError::Bad(format!(
            "Failed to parse object: expecting token of type [{wanted}] but found [{}]",
            token(v)
        ))),
    }
}

/// `v` as stock's `Map<String, String>`: text stays, any other value is its JSON text.
fn strings(v: Option<&Value>) -> Option<Value> {
    let Some(Value::Object(m)) = v else {
        return None;
    };
    let out: Map<String, Value> = m
        .iter()
        .map(|(k, v)| {
            let text = match v {
                Value::String(_) | Value::Null => v.clone(),
                other => Value::String(other.to_string()),
            };
            (k.clone(), text)
        })
        .collect();
    Some(Value::Object(out))
}

/// A value as text: strings as they are, anything else as its JSON.
fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn put_text(out: &mut Map<String, Value>, from: &Map<String, Value>, key: &str) {
    if let Some(v) = from.get(key).filter(|v| !v.is_null()) {
        out.insert(key.to_owned(), Value::String(text_of(v)));
    }
}

fn llm_spec(llm: &Map<String, Value>) -> Result<Value, AgentError> {
    let Some(id) = llm.get("model_id").filter(|v| !v.is_null()) else {
        return bad("model id is null");
    };
    let mut spec = Map::new();
    spec.insert("model_id".into(), Value::String(text_of(id)));
    if let Some(p) = strings(llm.get("parameters")) {
        spec.insert("parameters".into(), p);
    }
    Ok(Value::Object(spec))
}

fn tool_spec(tool: &Map<String, Value>) -> Result<Value, AgentError> {
    if tool.get("type").is_none_or(Value::is_null) {
        return bad("tool type is null");
    }
    let mut spec = Map::new();
    for key in ["type", "name", "description"] {
        put_text(&mut spec, tool, key);
    }
    for key in ["attributes", "parameters"] {
        if let Some(m) = strings(tool.get(key)) {
            spec.insert(key.to_owned(), m);
        }
    }
    spec.insert(
        "include_output_in_agent_response".into(),
        Value::Bool(tool.get("include_output_in_agent_response") == Some(&Value::Bool(true))),
    );
    if let Some(m) = strings(tool.get("config")) {
        spec.insert("config".into(), m);
    }
    Ok(Value::Object(spec))
}

fn window_of(v: &Value) -> Option<Value> {
    match v {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .map(Value::from),
        Value::String(s) => s.parse::<i64>().ok().map(Value::from),
        _ => None,
    }
}

fn memory_spec(memory: &Map<String, Value>) -> Value {
    let mut spec = Map::new();
    put_text(&mut spec, memory, "type");
    put_text(&mut spec, memory, "session_id");
    if let Some(w) = memory.get("window_size").and_then(window_of) {
        spec.insert("window_size".into(), w);
    }
    Value::Object(spec)
}

fn tools_of(list: &[Value]) -> Result<Vec<Value>, AgentError> {
    list.iter()
        .map(|o| tool_spec(o.as_object().unwrap_or(&Map::new())))
        .collect()
}

/// The document of a registration, checked as stock checks it.
///
/// # Errors
///
/// A field that is not what stock reads, or a definition it refuses.
pub fn parse(body: &Map<String, Value>) -> Result<Map<String, Value>, AgentError> {
    for key in ["name", "type", "description", "app_type"] {
        if let Some(v) = body.get(key)
            && matches!(v, Value::Null | Value::Object(_) | Value::Array(_))
        {
            return Err(AgentError::Bad(format!(
                "Can't get text on a {} for [{key}]",
                token(v)
            )));
        }
    }
    expect(body, "llm", "START_OBJECT")?;
    expect(body, "memory", "START_OBJECT")?;
    expect(body, "tools", "START_ARRAY")?;
    let Some(name) = body.get("name").filter(|v| !v.is_null()) else {
        return bad("Agent name can't be null");
    };
    let llm = body.get("llm").and_then(Value::as_object);
    if llm.is_none() && body.get("model").is_some_and(Value::is_object) {
        return bad("model_provider must be provided");
    }
    let llm = llm.map(llm_spec).transpose()?;
    let tools = body
        .get("tools")
        .and_then(Value::as_array)
        .map(|l| tools_of(l))
        .transpose()?;
    let memory = body
        .get("memory")
        .and_then(Value::as_object)
        .map(memory_spec);
    let name = text_of(name);
    if name.trim().is_empty() || name.chars().count() > MAX_NAME {
        return Err(AgentError::Bad(format!(
            "Agent name cannot be empty or exceed max length of {MAX_NAME} characters"
        )));
    }
    let Some(kind) = body.get("type") else {
        return bad("Agent type can't be null");
    };
    let kind = text_of(kind);
    let lower = kind.to_lowercase();
    if !TYPES.contains(&lower.as_str()) {
        return bad("Invalid Agent Type");
    }
    if lower == "conversational" && llm.is_none() {
        return bad("We need model information for the conversational agent type");
    }
    if lower == "conversational_v2" {
        let kind = memory.as_ref().and_then(|m| m.get("type")?.as_str());
        if !matches!(kind, Some("agentic_memory" | "remote_agentic_memory")) {
            return bad(
                "V2 agents (CONVERSATIONAL_V2) require memory configuration. Please configure \
                 'memory' with type 'agentic_memory' or 'remote_agentic_memory'.",
            );
        }
    }
    if lower == "plan_execute_and_reflect" && !body.get("parameters").is_some_and(Value::is_object)
    {
        return Err(AgentError::Server(
            "Cannot invoke \"java.util.Map.containsKey(Object)\" because the return value of \
             \"org.opensearch.ml.common.agent.MLAgent.getParameters()\" is null"
                .to_owned(),
        ));
    }
    if let Some(tools) = &tools {
        let mut seen = std::collections::HashSet::new();
        for tool in tools {
            let key = tool.get("name").or_else(|| tool.get("type"));
            if !seen.insert(key.map(text_of).unwrap_or_default()) {
                return bad("Duplicate tool defined in agent configuration");
            }
        }
    }
    let mut agent = Map::new();
    agent.insert("name".into(), Value::String(name));
    agent.insert("type".into(), Value::String(kind));
    put_text(&mut agent, body, "description");
    if let Some(llm) = llm {
        agent.insert("llm".into(), llm);
    }
    if let Some(tools) = tools {
        agent.insert("tools".into(), Value::Array(tools));
    }
    if let Some(p) = strings(body.get("parameters")) {
        agent.insert("parameters".into(), p);
    }
    if let Some(m) = memory {
        agent.insert("memory".into(), m);
    }
    put_text(&mut agent, body, "app_type");
    Ok(agent)
}

/// Whether `agent` is a plan-execute-and-reflect agent, which is stored with a companion.
#[must_use]
pub fn is_planner(agent: &Map<String, Value>) -> bool {
    agent
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| t.eq_ignore_ascii_case("plan_execute_and_reflect"))
}

/// The conversational agent a planner runs its steps through, registered with it.
#[must_use]
pub fn executor_of(agent: &Map<String, Value>) -> Map<String, Value> {
    let name = agent
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut executor = Map::new();
    executor.insert("name".into(), Value::String(format!("{name} (ReAct)")));
    executor.insert("type".into(), Value::String("CONVERSATIONAL".into()));
    executor.insert(
        "description".into(),
        Value::String(format!("Execution Agent for Plan Execute Reflect - {name}")),
    );
    for key in ["llm", "tools", "parameters", "memory"] {
        if let Some(v) = agent.get(key) {
            executor.insert(key.to_owned(), v.clone());
        }
    }
    executor
}

/// The fields of an update that change `agent`, merged as stock merges them.
///
/// # Errors
///
/// A type change, a bad name, or a memory stock refuses.
pub fn update_fields(
    agent: &Map<String, Value>,
    body: &Map<String, Value>,
) -> Result<Map<String, Value>, AgentError> {
    let mut fields = Map::new();
    if let Some(t) = body.get("type").filter(|v| !v.is_null())
        && agent.get("type").and_then(Value::as_str) != Some(text_of(t).as_str())
    {
        return bad("Agent type cannot be updated");
    }
    if let Some(n) = body.get("name").filter(|v| !v.is_null()) {
        let n = text_of(n);
        if n.trim().is_empty() || n.chars().count() > MAX_NAME {
            return Err(AgentError::Bad(format!(
                "Agent name cannot be empty or exceed max length of {MAX_NAME} characters"
            )));
        }
        fields.insert("name".into(), Value::String(n));
    }
    put_text(&mut fields, body, "description");
    if let Some(given) = body.get("llm").and_then(Value::as_object) {
        let mut merged = agent
            .get("llm")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if let Some(id) = given.get("model_id").filter(|v| !v.is_null()) {
            merged.insert("model_id".into(), Value::String(text_of(id)));
        }
        if let Some(Value::Object(p)) = strings(given.get("parameters")) {
            merge_into(&mut merged, "parameters", p);
        }
        fields.insert("llm".into(), Value::Object(merged));
    }
    if let Some(list) = body.get("tools").and_then(Value::as_array)
        && !list.is_empty()
    {
        fields.insert("tools".into(), Value::Array(tools_of(list)?));
    }
    if let Some(Value::Object(p)) = strings(body.get("parameters")) {
        let mut all = agent.clone();
        merge_into(&mut all, "parameters", p);
        if let Some(v) = all.remove("parameters") {
            fields.insert("parameters".into(), v);
        }
    }
    if let Some(given) = body.get("memory").and_then(Value::as_object) {
        if let Some(t) = given.get("type").filter(|v| !v.is_null())
            && text_of(t) != "conversation_index"
        {
            return Err(AgentError::Bad(format!(
                "Invalid memory type: {}",
                text_of(t)
            )));
        }
        let Some(old) = agent.get("memory").and_then(Value::as_object) else {
            return Err(AgentError::Server(
                "Cannot invoke \"org.opensearch.ml.common.agent.MLMemorySpec.getSessionId()\" \
                 because \"originalMemory\" is null"
                    .to_owned(),
            ));
        };
        let mut merged = old.clone();
        if let Value::Object(spec) = memory_spec(given) {
            merged.extend(spec);
        }
        fields.insert("memory".into(), Value::Object(merged));
    }
    put_text(&mut fields, body, "app_type");
    Ok(fields)
}

/// `inner[key]` with `extra`'s entries laid over it.
fn merge_into(inner: &mut Map<String, Value>, key: &str, extra: Map<String, Value>) {
    let mut all = inner
        .get(key)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    all.extend(extra);
    inner.insert(key.to_owned(), Value::Object(all));
}

#[cfg(test)]
mod tests;
