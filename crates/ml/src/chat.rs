//! What a `conversational` agent says to a chat model and reads back, on the three
//! function-calling interfaces stock's chat runner serves (OpenAI chat completions, Bedrock
//! converse, Gemini generate-content): the tool list the model is shown, the history and tool
//! results appended to its prompt, and the reply read as words or as a tool to run. No I/O: the
//! runner in `oss-node` makes the calls.

use serde_json::{Map, Value};

use crate::flow::escape;

/// The `_llm_interface` of OpenAI chat completions.
const OPENAI: &str = "openai/v1/chat/completions";
/// The `_llm_interface` of Bedrock converse with a Claude model.
const BEDROCK: &str = "bedrock/converse/claude";
/// The `_llm_interface` of Gemini generate-content.
const GEMINI: &str = "gemini/v1beta/generatecontent";

/// The refusal when an agent names no interface, or one that is not served.
pub const UNSUPPORTED: &str = "Running conversational agents is only supported with _llm_interface openai/v1/chat/completions, bedrock/converse/claude or gemini/v1beta/generatecontent";

/// The system prompt of the call that summarises a run that used all its rounds.
pub const SUMMARY_PROMPT: &str = "You are a concise and reliable Summary Agent.\nYour job is to read the user's message and return a clear, accurate, and compact summary of the content.\n\nInstructions:\n\n1. Produce a single coherent summary capturing the essential meaning of the input message.\n2. Do not omit important context or alter the original intent.\n3. Do not add new information or assumptions.\n4. Use neutral tone and simple phrasing.\n5. If the message contains multiple points, combine them into a unified summary.\n6. If the message is unclear or incomplete, summarize only what is present.\n7. Output only the summary text, with no explanations, no preambles, and no questions.\n\nYour only task is to summarize the message.";

/// The parameters a connector must not escape: they already hold JSON.
pub const NO_ESCAPE: &str = "_chat_history,_tools,_interactions,tool_configs";

/// How a model is spoken to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// OpenAI chat completions.
    OpenAi,
    /// Bedrock converse.
    Bedrock,
    /// Gemini generate-content.
    Gemini,
}

impl Style {
    /// The style of `_llm_interface` `name`, if it is served.
    #[must_use]
    pub fn of(name: &str) -> Option<Self> {
        match name {
            OPENAI => Some(Self::OpenAi),
            BEDROCK => Some(Self::Bedrock),
            GEMINI => Some(Self::Gemini),
            _ => None,
        }
    }
}

/// A tool the model asked for.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    /// The call's id, handed back with the result.
    pub id: String,
    /// The tool's name.
    pub name: String,
    /// The arguments, as the JSON text the model wrote.
    pub arguments: String,
    /// The model's message, kept to its first tool call, appended to the prompt.
    pub message: Value,
}

/// What the model answered.
#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    /// Words: the answer.
    Text(String),
    /// A tool to run.
    Tool(ToolCall),
}

fn missing(path: &str) -> String {
    format!("Missing property in path $['{path}']")
}

fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn words(content: Option<&Value>) -> Result<Reply, String> {
    match content {
        None | Some(Value::Null) => {
            Err("Cannot invoke \"Object.toString()\" because \"response\" is null".to_owned())
        }
        Some(c) => Ok(Reply::Text(text_of(c))),
    }
}

/// `message` keeping only the first tool call among the parts under `key`.
fn first_call(message: &Value, key: &str, call: &str) -> Value {
    let mut out = message.clone();
    let mut seen = false;
    let parts = message.get(key).and_then(Value::as_array);
    if let (Some(parts), Some(slot)) = (parts, out.get_mut(key)) {
        let kept: Vec<Value> = parts
            .iter()
            .filter(|p| {
                let is_call = p.get(call).is_some_and(|c| !c.is_null());
                let keep = !(is_call && seen);
                seen |= is_call;
                keep
            })
            .cloned()
            .collect();
        *slot = Value::Array(kept);
    }
    out
}

/// The model's answer `data` (its response's `dataAsMap`) read as words or a tool call.
///
/// # Errors
///
/// The text stock fails with when the answer lacks the field its interface names.
pub fn parse(style: Style, data: &Value) -> Result<Reply, String> {
    match style {
        Style::Bedrock => {
            let message = data
                .pointer("/output/message")
                .filter(|_| data.get("output").is_some_and(Value::is_object))
                .ok_or_else(|| missing("output"))?;
            let content = message.get("content").and_then(Value::as_array);
            if data.get("stopReason").and_then(Value::as_str) == Some("tool_use") {
                for part in content.into_iter().flatten() {
                    if let Some(u) = part.get("toolUse").filter(|u| u.is_object()) {
                        let field = |k: &str| u.get(k).map(text_of).unwrap_or_default();
                        return Ok(Reply::Tool(ToolCall {
                            id: field("toolUseId"),
                            name: field("name"),
                            arguments: u.get("input").map(Value::to_string).unwrap_or_default(),
                            message: first_call(message, "content", "toolUse"),
                        }));
                    }
                }
            }
            words(content.and_then(|c| c.first()).and_then(|c| c.get("text")))
        }
        Style::Gemini => {
            let content = data
                .pointer("/candidates/0/content")
                .ok_or_else(|| missing("candidates"))?;
            let parts = content.get("parts").and_then(Value::as_array);
            if let Some(t) = parts
                .and_then(|p| p.first())
                .and_then(|p| p.get("text"))
                .filter(|t| !t.is_null())
            {
                return Ok(Reply::Text(text_of(t)));
            }
            for part in parts.into_iter().flatten() {
                if let Some(c) = part.get("functionCall").filter(|c| c.is_object()) {
                    let name = c.get("name").map(text_of).unwrap_or_default();
                    return Ok(Reply::Tool(ToolCall {
                        id: name.clone(),
                        name,
                        arguments: c.get("args").map(Value::to_string).unwrap_or_default(),
                        message: first_call(content, "parts", "functionCall"),
                    }));
                }
            }
            words(None)
        }
        Style::OpenAi => {
            let message = data
                .pointer("/choices/0/message")
                .ok_or_else(|| missing("choices"))?;
            if let Some(call) = message
                .get("tool_calls")
                .and_then(Value::as_array)
                .and_then(|l| l.first())
                .filter(|c| c.is_object())
            {
                let function = call.get("function");
                let field = |v: Option<&Value>, k: &str| {
                    v.and_then(|f| f.get(k)).map(text_of).unwrap_or_default()
                };
                return Ok(Reply::Tool(ToolCall {
                    id: field(Some(call), "id"),
                    name: field(function, "name"),
                    arguments: field(function, "arguments"),
                    message: message.clone(),
                }));
            }
            words(message.get("content"))
        }
    }
}

/// One finished turn of the history, as the prompt carries it.
#[must_use]
pub fn history_turn(style: Style, question: &str, answer: &str) -> String {
    let (q, a) = (escape(question), escape(answer));
    match style {
        Style::Bedrock => format!(
            "{{\"role\":\"user\",\"content\":[{{\"text\":\"{q}\"}}]}}, {{\"role\":\"assistant\",\"content\":[{{\"text\":\"{a}\"}}]}}, "
        ),
        Style::Gemini => format!(
            "{{\"role\":\"user\",\"parts\":[{{\"text\":\"{q}\"}}]}}, {{\"role\":\"model\",\"parts\":[{{\"text\":\"{a}\"}}]}}, "
        ),
        Style::OpenAi => format!(
            "{{\"role\":\"user\",\"content\":\"{q}\"}}, {{\"role\":\"assistant\",\"content\":\"{a}\"}}, "
        ),
    }
}

/// A tool's answer (or its failure, `error`) as the prompt carries it.
#[must_use]
pub fn tool_result(style: Style, id: &str, name: &str, answer: &str, error: bool) -> String {
    let (e, id, name) = (escape(answer), escape(id), escape(name));
    match style {
        Style::Bedrock => format!(
            "{{\"role\":\"user\",\"content\":[{{\"toolResult\":{{\"content\":[{{\"text\":\"{e}\"}}],{}\"toolUseId\":\"{id}\"}}}}]}}",
            if error { "" } else { "\"status\":null," }
        ),
        Style::Gemini => format!(
            "{{\"role\":\"user\",\"parts\":[{{\"functionResponse\":{{\"name\":\"{name}\",\"response\":{{\"text\":\"{e}\"}}}}}}]}}"
        ),
        Style::OpenAi if error => {
            format!("{{\"role\":\"tool\",\"tool_call_id\":\"{id}\",\"content\":\"{e}\"}}")
        }
        Style::OpenAi => {
            format!("{{\"tool_call_id\":\"{id}\",\"content\":\"{e}\",\"role\":\"tool\"}}")
        }
    }
}

/// A tool as the model is shown it.
#[derive(Clone, Debug)]
pub struct ToolEntry {
    /// The name the model calls it by.
    pub name: String,
    /// What it does.
    pub description: String,
    /// Its input schema as JSON text; none leaves the connector's own placeholder.
    pub schema: Option<String>,
    /// Whether the schema is strict (OpenAI only).
    pub strict: bool,
}

fn without_additional(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.iter()
                .filter(|(k, _)| k.as_str() != "additionalProperties")
                .map(|(k, x)| (k.clone(), without_additional(x)))
                .collect::<Map<_, _>>(),
        ),
        Value::Array(l) => Value::Array(l.iter().map(without_additional).collect()),
        other => other.clone(),
    }
}

/// The `tool_configs` parameter: every tool in the model's function-list form.
#[must_use]
pub fn tool_configs(style: Style, tools: &[ToolEntry]) -> String {
    let entries: Vec<String> = tools
        .iter()
        .map(|t| {
            let (name, description) = (escape(&t.name), escape(&t.description));
            match style {
                Style::Bedrock => format!(
                    "{{\"toolSpec\":{{\"name\":\"{name}\",\"description\":\"{description}\",\"inputSchema\": {{\"json\": {} }} }}}}",
                    t.schema.as_deref().unwrap_or("${tool.attributes.input_schema}")
                ),
                Style::Gemini => {
                    let schema = t.schema.as_deref().map_or_else(
                        || "${tool.attributes.input_schema_cleaned}".to_owned(),
                        |s| {
                            serde_json::from_str::<Value>(s)
                                .map_or_else(|_| s.to_owned(), |v| without_additional(&v).to_string())
                        },
                    );
                    format!(
                        "{{\"name\":\"{name}\",\"description\":\"{description}\",\"parameters\":{schema}}}"
                    )
                }
                Style::OpenAi => format!(
                    "{{\"type\": \"function\", \"function\": {{ \"name\": \"{name}\", \"description\": \"{description}\", \"parameters\": {}, \"strict\": {} }} }}",
                    t.schema.as_deref().unwrap_or("${tool.attributes.input_schema}"),
                    t.strict
                ),
            }
        })
        .collect();
    let joined = entries.join(", ");
    match style {
        Style::Bedrock => format!(", \"toolConfig\": {{\"tools\": [{joined}]}}"),
        Style::Gemini => format!(
            ", \"tools\": [{{\"functionDeclarations\": [{joined}]}}], \"toolConfig\": {{\"functionCallingConfig\": {{\"mode\": \"AUTO\"}}}}"
        ),
        Style::OpenAi => format!(", \"tools\": [{joined}], \"parallel_tool_calls\": false"),
    }
}

#[cfg(test)]
mod tests;
