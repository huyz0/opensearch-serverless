//! `agents/{id}/_execute` for `flow` and `conversational_flow` agents: each tool in turn, its
//! answer handed to the next as `<name>.output`, the last answer (and any a tool asks to show)
//! returned in stock's `inference_results` shape.
//!
//! A run is bounded three ways, each a refusal with its own text rather than a truncation:
//! the tools an agent lists (steps), the calls its tools make to a model, a search or another
//! agent, and the tokens those pass (a quarter of the bytes of every text sent and answered).
//! The bounds cover the whole run, nested agents included. An agent that reaches itself, or is
//! reached through more than [`MAX_DEPTH`] agents, is refused.

use std::collections::BTreeMap;

use oss_format::DocKind;
use oss_ml::flow::{escape, text, tool_name, tool_params, type_of};
use oss_rest::{JSON, Request, Response, RestError};
use serde_json::{Map, Value, json};

use super::{MlService, bad, refuse};

/// The most agents a run may pass through.
pub(super) const MAX_DEPTH: usize = 10;

/// The bounds of one run, node scope.
#[derive(Clone, Copy, Debug)]
pub struct AgentLimits {
    /// The most tools one agent lists.
    pub max_steps: usize,
    /// The most model, search and agent-tool calls a whole run makes.
    pub max_calls: u32,
    /// The most tokens a whole run passes.
    pub max_tokens: u64,
}

impl Default for AgentLimits {
    fn default() -> Self {
        Self {
            max_steps: 10,
            max_calls: 20,
            max_tokens: 100_000,
        }
    }
}

impl AgentLimits {
    /// The defaults, each overridden by `OSS_ML_AGENT_MAX_STEPS`, `OSS_ML_AGENT_MAX_CALLS`
    /// or `OSS_ML_AGENT_MAX_TOKENS` when it holds a number.
    #[must_use]
    pub fn from_env() -> Self {
        fn read<T: std::str::FromStr>(name: &str) -> Option<T> {
            std::env::var(name).ok()?.trim().parse().ok()
        }
        let d = Self::default();
        Self {
            max_steps: read("OSS_ML_AGENT_MAX_STEPS").unwrap_or(d.max_steps),
            max_calls: read("OSS_ML_AGENT_MAX_CALLS").unwrap_or(d.max_calls),
            max_tokens: read("OSS_ML_AGENT_MAX_TOKENS").unwrap_or(d.max_tokens),
        }
    }
}

/// What one run has spent, and the agents it is inside.
pub(super) struct Run {
    limits: AgentLimits,
    calls: u32,
    tokens: u64,
    pub(super) chain: Vec<String>,
}

impl Run {
    pub(super) fn new(limits: AgentLimits) -> Self {
        Self {
            limits,
            calls: 0,
            tokens: 0,
            chain: Vec::new(),
        }
    }

    /// The most tools one agent may list.
    pub(super) fn max_steps(&self) -> usize {
        self.limits.max_steps
    }

    /// Counts one call; refuses the one past the bound.
    pub(super) fn call(&mut self) -> Result<(), RestError> {
        if self.calls >= self.limits.max_calls {
            return Err(refuse(
                429,
                "es_rejected_execution_exception",
                // ALLOC: error path; one message.
                format!(
                    "The agent run passed its limit of {} tool calls",
                    self.limits.max_calls
                ),
            ));
        }
        self.calls = self.calls.saturating_add(1);
        Ok(())
    }

    /// Counts the tokens of `texts`; refuses once the run has passed its bound.
    pub(super) fn spend<'a>(
        &mut self,
        texts: impl IntoIterator<Item = &'a str>,
    ) -> Result<(), RestError> {
        for t in texts {
            self.tokens = self.tokens.saturating_add(oss_ml::flow::tokens(t));
        }
        if self.tokens > self.limits.max_tokens {
            return Err(refuse(
                429,
                "es_rejected_execution_exception",
                // ALLOC: error path; one message.
                format!(
                    "The agent run passed its limit of {} tokens",
                    self.limits.max_tokens
                ),
            ));
        }
        Ok(())
    }
}

pub(super) fn not_found(id: &str) -> RestError {
    refuse(
        404,
        "status_exception",
        // ALLOC: error path; one message.
        format!("Failed to find agent with the provided agent id: {id}"),
    )
}

impl MlService {
    /// `POST /agents/{id}/_execute`.
    pub(crate) fn execute_agent(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let id = Self::agent_id(req)?;
        let body = Self::body_or_empty(req)?;
        let given = match body.get("parameters") {
            None | Some(Value::Null) => BTreeMap::new(),
            Some(Value::Object(p)) => p.iter().map(|(k, v)| (k.clone(), text(v))).collect(),
            Some(_) => return Err(bad("[parameters] must be an object")),
        };
        let mut marker = self.marker(req)?;
        let mut doc = Self::doc_buffer(req)?;
        let mut run = Run::new(self.agent_limits);
        let out = self.run_agent(&id, &given, &mut run, req, (&mut marker, &mut doc))?;
        resp.send(200, JSON, out.to_string().as_bytes())
    }

    /// Runs agent `id` with `given` as the request's parameters: the `inference_results`
    /// document.
    pub(super) fn run_agent(
        &self,
        id: &str,
        given: &BTreeMap<String, String>,
        run: &mut Run,
        req: &mut Request<'_>,
        (marker, doc): (&mut [u8], &mut [u8]),
    ) -> Result<Value, RestError> {
        let agent = self
            .stored_in(DocKind::MlAgents, id, marker, doc)?
            .ok_or_else(|| not_found(id))?;
        let kind = agent
            .get("type")
            .map(text)
            .unwrap_or_default()
            .to_ascii_lowercase();
        if kind == "plan_execute_and_reflect" {
            run.chain.push(id.to_owned());
            let out = self.plan(&agent, given, run, req, (marker, doc));
            run.chain.pop();
            return out;
        }
        if kind == "conversational" {
            run.chain.push(id.to_owned());
            let out = self.chat(&agent, given, run, req, marker, doc);
            run.chain.pop();
            return out;
        }
        if kind != "flow" && kind != "conversational_flow" {
            return Err(refuse(
                501,
                "not_implemented",
                // ALLOC: error path; one message.
                format!("Running {kind} agents is not served by this node yet"),
            ));
        }
        // A conversational flow with a memory records the turn it answers.
        let memory = (kind == "conversational_flow"
            && agent.get("memory").is_some_and(Value::is_object))
        .then(|| given.get("memory_id"))
        .flatten();
        if let Some(memory_id) = memory {
            if !given.contains_key("question") {
                return Err(bad(
                    "the parameter [question] is required for an agent with memory",
                ));
            }
            self.memory_doc(memory_id)?;
        }
        let tools: Vec<&Map<String, Value>> = match agent.get("tools") {
            Some(Value::Array(t)) => t.iter().filter_map(Value::as_object).collect(),
            _ => Vec::new(),
        };
        if tools.is_empty() {
            return Err(bad("no tool configured"));
        }
        if tools.len() > run.limits.max_steps {
            return Err(bad(format!(
                "The agent lists {} tools, over the limit of {} steps",
                tools.len(),
                run.limits.max_steps
            )));
        }
        run.chain.push(id.to_owned());
        let out = self.flow(&tools, &kind, given, run, req, (marker, doc));
        run.chain.pop();
        let (out, last) = out?;
        if let Some(memory_id) = memory {
            self.record_turn(memory_id, given, &last)?;
        }
        Ok(out)
    }

    fn flow(
        &self,
        tools: &[&Map<String, Value>],
        kind: &str,
        given: &BTreeMap<String, String>,
        run: &mut Run,
        req: &mut Request<'_>,
        (marker, doc): (&mut [u8], &mut [u8]),
    ) -> Result<(Value, (String, String)), RestError> {
        let named = kind == "conversational_flow" || tools.len() > 1;
        let mut shared = BTreeMap::new();
        let mut outputs = Vec::new();
        let mut last_answer = (String::new(), String::new());
        for (at, tool) in tools.iter().enumerate() {
            let name = tool_name(tool);
            let params = tool_params(tool, &shared, given);
            let answer = self.run_tool(&type_of(tool), &params, run, req, (marker, doc))?;
            let last = at.saturating_add(1) == tools.len();
            if last || tool.get("include_output_in_agent_response") == Some(&Value::Bool(true)) {
                let label = if named { name.as_str() } else { "response" };
                outputs.push(json!({"name": label, "result": answer}));
            }
            shared.insert(format!("{name}.output"), escape(&answer));
            last_answer = (name, answer);
        }
        Ok((
            json!({"inference_results": [{"output": outputs}]}),
            last_answer,
        ))
    }

    /// Adds the turn just answered to memory `memory_id`: the question, and the last tool's
    /// answer under `<tool>.output`.
    fn record_turn(
        &self,
        memory_id: &str,
        given: &BTreeMap<String, String>,
        (name, answer): &(String, String),
    ) -> Result<(), RestError> {
        let mut info = Map::new();
        info.insert(format!("{name}.output"), Value::String(answer.clone()));
        let mut body = Map::new();
        body.insert(
            "input".into(),
            Value::String(given.get("question").cloned().unwrap_or_default()),
        );
        body.insert("additional_info".into(), Value::Object(info));
        let now = crate::knn_model_doc::iso(super::now_millis());
        let message = oss_ml::memory::new_message(memory_id, &body, &now).map_err(|r| bad(r.0))?;
        let store = self.memory_store()?;
        store.put(super::memory::MESSAGE, None, &Value::Object(message))?;
        let mut memory = self.memory_doc(memory_id)?;
        memory.insert("updated_time".into(), Value::String(now));
        store.put(super::memory::META, Some(memory_id), &Value::Object(memory))?;
        Ok(())
    }
}
