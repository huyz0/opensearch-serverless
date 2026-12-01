//! `agents/{id}/_execute` for a `conversational` agent: the chat model is asked, it names a
//! tool, the tool runs, its answer goes back to the model, until the model answers in words or
//! `max_iteration` calls have been made. With a `memory`, the question and every step are
//! written to the conversation.
//!
//! The model is spoken to in the function-calling form of its `_llm_interface`; see
//! [`oss_ml::chat`]. Every model call and tool call is counted against the run's bounds.

use std::collections::BTreeMap;

use oss_ml::chat::{
    NO_ESCAPE, Reply, Style, ToolCall, ToolEntry, UNSUPPORTED, history_turn, parse, tool_configs,
    tool_result,
};
use oss_ml::flow::text;
use oss_rest::{Request, RestError};
use serde_json::{Map, Value, json};

use super::agent_run::Run;
use super::agent_turn::Turn;
use super::mcp::Found;
use super::memory::MESSAGE;
use super::{MlService, bad, refuse};

/// The default `max_iteration`.
const DEFAULT_ITERATIONS: usize = 10;
/// The default `message_history_limit`.
const DEFAULT_HISTORY: usize = 10;
/// The system prompt when the agent has none.
const SYSTEM_PROMPT: &str = "You are a helpful assistant.";

type Params = BTreeMap<String, String>;

/// One conversational run: what it says to the model and where its steps are written.
struct Chat<'a> {
    style: Style,
    model_id: String,
    params: Params,
    question: String,
    max: usize,
    specs: Vec<(String, &'a Map<String, Value>)>,
    interactions: String,
    turn: Option<Turn>,
    /// The tools taken from the agent's MCP connectors.
    mcp: Found,
}

impl Chat<'_> {
    /// Whether the agent has a tool of this name, its own or an MCP server's.
    fn has(&self, name: &str) -> bool {
        self.specs.iter().any(|(n, _)| n == name)
            || self.mcp.tools.iter().any(|(_, t)| t.name == name)
    }
}

fn read_params(into: &mut Params, from: Option<&Value>) {
    if let Some(Value::Object(m)) = from {
        for (k, v) in m {
            into.insert(k.clone(), text(v));
        }
    }
}

fn number(params: &Params, key: &str, default: usize) -> Result<usize, RestError> {
    params.get(key).map_or(Ok(default), |v| {
        v.trim()
            .parse()
            // ALLOC: error path; one message.
            .map_err(|_| bad(format!("Invalid value for [{key}]: {v}")))
    })
}

impl MlService {
    /// Runs the `conversational` agent `agent` with `given` over its parameters.
    pub(super) fn chat(
        &self,
        agent: &Map<String, Value>,
        given: &Params,
        run: &mut Run,
        req: &mut Request<'_>,
        marker: &mut [u8],
        doc: &mut [u8],
    ) -> Result<Value, RestError> {
        let mut params = Params::new();
        read_params(&mut params, agent.get("parameters"));
        let llm = agent.get("llm");
        read_params(&mut params, llm.and_then(|l| l.get("parameters")));
        params.extend(given.iter().map(|(k, v)| (k.clone(), v.clone())));
        let style = params
            .get("_llm_interface")
            .and_then(|i| Style::of(i))
            .ok_or_else(|| refuse(501, "not_implemented", UNSUPPORTED))?;
        let model_id = llm
            .and_then(|l| l.get("model_id"))
            .map(text)
            .ok_or_else(|| bad("the agent has no llm model_id"))?;
        let question = params
            .get("question")
            .cloned()
            .ok_or_else(|| bad("the parameter [question] is required"))?;
        let max = number(&params, "max_iteration", DEFAULT_ITERATIONS)?;
        let specs: Vec<(String, &Map<String, Value>)> = match agent.get("tools") {
            Some(Value::Array(t)) => t
                .iter()
                .filter_map(Value::as_object)
                .map(|s| (oss_ml::flow::tool_name(s), s))
                .collect(),
            _ => Vec::new(),
        };
        if specs.len() > run.max_steps() {
            return Err(bad(format!(
                "The agent lists {} tools, over the limit of {} steps",
                specs.len(),
                run.max_steps()
            )));
        }
        let mut chat = Chat {
            style,
            model_id,
            params,
            question,
            max,
            specs,
            interactions: String::new(),
            turn: None,
            mcp: Found {
                tools: Vec::new(),
                sessions: Vec::new(),
            },
        };
        if let Some(raw) = chat.params.get("mcp_connectors").cloned() {
            chat.mcp = self.mcp_resolve(&raw, marker, doc);
        }
        let history = if agent.get("memory").is_some_and(Value::is_object) {
            self.begin_memory(&mut chat, req)?
        } else {
            String::new()
        };
        chat.params.insert("_chat_history".to_owned(), history);
        self.converse(&mut chat, run, req, (marker, doc))
    }

    /// Opens the conversation (a new memory when no `memory_id` is given) and reads its
    /// history as the prompt carries it.
    fn begin_memory(
        &self,
        chat: &mut Chat<'_>,
        req: &mut Request<'_>,
    ) -> Result<String, RestError> {
        let given = chat.params.get("memory_id").cloned();
        let turn = self.open_turn(req, given.as_deref(), &chat.question)?;
        let mut history = String::new();
        if given.is_some() {
            let limit = number(&chat.params, "message_history_limit", DEFAULT_HISTORY)?;
            let found = self.memory_store()?.search(
                MESSAGE,
                &json!({"query": {"bool": {"filter": [{"term": {"memory_id": turn.memory}}],
                            "must_not": [{"exists": {"field": "trace_number"}}]}},
                        "sort": [{"create_time": {"order": "desc"}}], "size": limit}),
            )?;
            let mut turns: Vec<&Value> = found
                .pointer("/hits/hits")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .collect();
            turns.reverse();
            for hit in turns {
                let part = |k: &str| {
                    hit.pointer(&format!("/_source/{k}"))
                        .and_then(Value::as_str)
                };
                if let (Some(q), Some(a)) = (part("input"), part("response")) {
                    history.push_str(&history_turn(chat.style, q, a));
                }
            }
        }
        chat.turn = Some(turn);
        Ok(history)
    }

    fn converse(
        &self,
        chat: &mut Chat<'_>,
        run: &mut Run,
        req: &mut Request<'_>,
        (marker, doc): (&mut [u8], &mut [u8]),
    ) -> Result<Value, RestError> {
        let mut round = 1usize;
        loop {
            let data = self.ask(chat, run, marker, doc)?;
            let reply =
                parse(chat.style, &data).map_err(|e| refuse(500, "illegal_state_exception", e))?;
            match reply {
                Reply::Text(words) => {
                    self.trace(chat, &chat.question.clone(), &words, "LLM")?;
                    return self.finish(chat, &words);
                }
                Reply::Tool(call) => {
                    let raw = data.to_string();
                    self.trace(chat, &chat.question.clone(), &raw, "LLM")?;
                    if !chat.has(&call.name) {
                        return self.finish(chat, &raw);
                    }
                    if round >= chat.max.saturating_sub(1) {
                        let plain = format!(
                            "Agent reached maximum iterations ({}) without completing the task",
                            chat.max
                        );
                        self.trace(chat, &chat.question.clone(), &plain, "LLM")?;
                        return self.finish(chat, &plain);
                    }
                    self.use_tool(chat, &call, run, req, (marker, doc))?;
                    round = round.saturating_add(1);
                }
            }
        }
    }

    /// One call of the model with the steps so far: its answer's `dataAsMap`.
    fn ask(
        &self,
        chat: &Chat<'_>,
        run: &mut Run,
        marker: &mut [u8],
        doc: &mut [u8],
    ) -> Result<Value, RestError> {
        let mut call = chat.params.clone();
        let datetime =
            (call.get("inject_datetime").map(String::as_str) == Some("true")).then(|| {
                format!(
                    "Current date and time: {}",
                    crate::knn_model_doc::iso(super::now_millis())
                )
            });
        match (call.get("system_prompt").cloned(), &datetime) {
            (Some(p), Some(d)) => {
                call.insert("system_prompt".into(), format!("{p}\n\n{d}"));
            }
            (None, Some(d)) => {
                call.insert("system_prompt".into(), format!("{SYSTEM_PROMPT}\n\n{d}"));
            }
            (None, None) => {
                call.insert("system_prompt".into(), SYSTEM_PROMPT.to_owned());
            }
            (Some(_), None) => {}
        }
        call.entry("no_escape_params".into())
            .or_insert_with(|| NO_ESCAPE.to_owned());
        call.insert("_interactions".into(), chat.interactions.clone());
        call.insert("tool_configs".into(), self.configs(chat));
        run.call()?;
        run.spend(call.values().map(String::as_str))?;
        let parameters: Map<String, Value> = call
            .into_iter()
            .map(|(k, v)| (k, Value::String(v)))
            .collect();
        let mut body = Map::new();
        body.insert("parameters".into(), Value::Object(parameters));
        let out = self.predict_inner(&chat.model_id, &body, marker, doc)?;
        run.spend([out.as_str()])?;
        let answer: Value = serde_json::from_str(&out).map_err(|_| {
            refuse(
                500,
                "illegal_state_exception",
                "the model's answer is not JSON",
            )
        })?;
        Ok(answer
            .pointer("/inference_results/0/output/0/dataAsMap")
            .cloned()
            .unwrap_or(Value::Null))
    }

    /// The `tool_configs` parameter: the agent's tools as the model's function list.
    fn configs(&self, chat: &Chat<'_>) -> String {
        let registry = super::tools::registry();
        let entries: Vec<ToolEntry> = chat
            .specs
            .iter()
            .map(|(name, spec)| {
                let kind = oss_ml::flow::type_of(spec);
                let known = registry
                    .iter()
                    .find(|t| t.get("name").and_then(Value::as_str) == Some(kind.as_str()));
                let description = spec
                    .get("description")
                    .or_else(|| known.and_then(|t| t.get("description")))
                    .map(text)
                    .unwrap_or_default();
                let attributes = spec
                    .get("attributes")
                    .filter(|a| a.is_object())
                    .or_else(|| known.and_then(|t| t.get("attributes")));
                ToolEntry {
                    name: name.clone(),
                    description,
                    schema: attributes.and_then(|a| a.get("input_schema")).map(text),
                    strict: attributes
                        .and_then(|a| a.get("strict"))
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                }
            })
            .chain(chat.mcp.tools.iter().map(|(_, t)| ToolEntry {
                name: t.name.clone(),
                description: t.description.clone(),
                schema: Some(t.input_schema.clone()),
                strict: false,
            }))
            .collect();
        tool_configs(chat.style, &entries)
    }

    /// Runs the tool the model asked for and appends what it said and what the tool answered
    /// to the prompt. A tool that fails is told to the model; a bound is not.
    fn use_tool(
        &self,
        chat: &mut Chat<'_>,
        call: &ToolCall,
        run: &mut Run,
        req: &mut Request<'_>,
        (marker, doc): (&mut [u8], &mut [u8]),
    ) -> Result<(), RestError> {
        if let Some((connector, _)) = chat.mcp.tools.iter().find(|(_, t)| t.name == call.name) {
            let connector = connector.clone();
            return self.use_mcp(chat, call, &connector, run);
        }
        let Some((_, spec)) = chat.specs.iter().find(|(n, _)| *n == call.name) else {
            return Ok(());
        };
        let spec = *spec;
        let kind = oss_ml::flow::type_of(spec);
        let mut params = Params::new();
        read_params(&mut params, spec.get("parameters"));
        if let Ok(Value::Object(args)) = serde_json::from_str::<Value>(&call.arguments) {
            for (k, v) in &args {
                params.insert(k.clone(), text(v));
            }
        }
        let assistant = call.message.to_string();
        if kind == "IndexMappingTool" && !params.contains_key("index") {
            let note = format!(
                "Failed to run the tool {} due to wrong input {}.",
                call.name, call.arguments
            );
            self.trace(chat, &call.arguments, &note, &call.name)?;
            chat.interactions.push_str(&format!(", {assistant}"));
            return Ok(());
        }
        let (answer, failed) = match self.run_tool(&kind, &params, run, req, (marker, doc)) {
            Ok(a) => (a, false),
            Err(e) if e.status() == 429 => return Err(e),
            Err(e) => {
                let reason = e
                    .as_exception()
                    .map(|x| x.reason().to_owned())
                    .unwrap_or_default();
                (reason, true)
            }
        };
        let (shown, told) = if failed {
            (
                format!(
                    "Failed to run the tool {} with the error message {answer}.",
                    call.name
                ),
                format!("Tool {} failed: {answer}", call.name),
            )
        } else {
            (answer.clone(), answer)
        };
        self.trace(chat, &call.arguments, &shown, &call.name)?;
        chat.interactions.push_str(&format!(
            ", {assistant}, {}",
            tool_result(chat.style, &call.id, &call.name, &told, failed)
        ));
        Ok(())
    }

    /// Runs the MCP tool the model asked for, as `use_tool` runs the others.
    fn use_mcp(
        &self,
        chat: &mut Chat<'_>,
        call: &ToolCall,
        connector: &str,
        run: &mut Run,
    ) -> Result<(), RestError> {
        run.call()?;
        run.spend([call.arguments.as_str()])?;
        let (answer, failed) =
            match self.mcp_call(&mut chat.mcp, connector, &call.name, &call.arguments) {
                Ok(a) => (a, false),
                Err(e) => {
                    let reason = e
                        .as_exception()
                        .map(|x| x.reason().to_owned())
                        .unwrap_or_default();
                    (reason, true)
                }
            };
        run.spend([answer.as_str()])?;
        let (shown, told) = if failed {
            (
                format!(
                    "Failed to run the tool {} with the error message {answer}.",
                    call.name
                ),
                format!("Tool {} failed: {answer}", call.name),
            )
        } else {
            (answer.clone(), answer)
        };
        self.trace(chat, &call.arguments, &shown, &call.name)?;
        chat.interactions.push_str(&format!(
            ", {}, {}",
            call.message,
            tool_result(chat.style, &call.id, &call.name, &told, failed)
        ));
        Ok(())
    }

    /// Writes one step of the run to the conversation, when it has one.
    fn trace(
        &self,
        chat: &mut Chat<'_>,
        input: &str,
        response: &str,
        origin: &str,
    ) -> Result<(), RestError> {
        match chat.turn.as_mut() {
            Some(turn) => self.trace_step(turn, input, response, origin),
            None => Ok(()),
        }
    }

    /// Answers `words`, after writing them to the turn's message.
    fn finish(&self, chat: &mut Chat<'_>, words: &str) -> Result<Value, RestError> {
        let mut output = Vec::new();
        if let Some(turn) = &chat.turn {
            self.close_turn(turn, words)?;
            output.push(json!({"name": "memory_id", "result": turn.memory}));
            output.push(json!({"name": "parent_interaction_id", "result": turn.parent}));
        }
        output.push(json!({"name": "response",
            "dataAsMap": {"additional_info": {}, "response": words}}));
        Ok(json!({"inference_results": [{"output": output}]}))
    }
}
