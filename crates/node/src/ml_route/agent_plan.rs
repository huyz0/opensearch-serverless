//! `agents/{id}/_execute` for a `plan_execute_and_reflect` agent: a planner model writes a plan
//! as JSON, the executor agent (a conversational agent registered with the planner) runs its
//! first step, the planner is shown the result and revises the plan, until it returns a result
//! or `max_steps` steps have run. The question, each step and the answer are written to a
//! conversation memory.

use std::collections::BTreeMap;

use oss_ml::chat::{Reply, Style, parse};
use oss_ml::flow::{text, tool_name, type_of};
use oss_ml::plan::{
    DEFAULT_EXECUTOR_HISTORY, DEFAULT_EXECUTOR_ITERATIONS, DEFAULT_MAX_STEPS, ORIGIN, Plan,
    planner_system_prompt, prompt, read, step_blocks, substitute, tools_prompt,
};
use oss_rest::{Request, RestError};
use serde_json::{Map, Value, json};

use super::agent_run::{Run, not_found};
use super::{MlService, bad, refuse};
use oss_format::DocKind;

type Params = BTreeMap<String, String>;

fn read_params(into: &mut Params, from: Option<&Value>) {
    if let Some(Value::Object(m)) = from {
        for (k, v) in m {
            into.insert(k.clone(), text(v));
        }
    }
}

fn failed(reason: impl Into<String>) -> RestError {
    refuse(500, "illegal_state_exception", reason)
}

impl MlService {
    /// Runs the `plan_execute_and_reflect` agent `agent` with `given` over its parameters.
    pub(super) fn plan(
        &self,
        agent: &Map<String, Value>,
        given: &Params,
        run: &mut Run,
        req: &mut Request<'_>,
        (marker, doc): (&mut [u8], &mut [u8]),
    ) -> Result<Value, RestError> {
        let mut params = Params::new();
        read_params(&mut params, agent.get("parameters"));
        read_params(
            &mut params,
            agent.get("llm").and_then(|l| l.get("parameters")),
        );
        let system = given
            .get("system_prompt")
            .or_else(|| params.get("system_prompt"))
            .cloned();
        params.extend(given.iter().map(|(k, v)| (k.clone(), v.clone())));
        let style = params
            .get("_llm_interface")
            .and_then(|i| Style::of(i))
            .ok_or_else(|| {
                refuse(
                    501,
                    "not_implemented",
                    "Running plan_execute_and_reflect agents needs a supported _llm_interface",
                )
            })?;
        let model_id = agent
            .get("llm")
            .and_then(|l| l.get("model_id"))
            .map(text)
            .ok_or_else(|| bad("the agent has no llm model_id"))?;
        let question = params
            .get("question")
            .cloned()
            .ok_or_else(|| bad("the parameter [question] is required"))?;
        let max = params.get("max_steps").map_or(Ok(DEFAULT_MAX_STEPS), |v| {
            v.trim()
                .parse()
                // ALLOC: error path; one message.
                .map_err(|_| bad(format!("Invalid value for [max_steps]: {v}")))
        })?;
        let executor_id = params
            .get("executor_agent_id")
            .cloned()
            .ok_or_else(|| bad("the parameter [executor_agent_id] is required"))?;
        let executor = self
            .stored_in(DocKind::MlAgents, &executor_id, marker, doc)?
            .ok_or_else(|| not_found(&executor_id))?;
        let mut turn =
            self.open_turn(req, params.get("memory_id").map(String::as_str), &question)?;
        let tools = tools_prompt(&self.tool_descriptions(agent));
        let mut done = Done::default();
        let mut executor_memory: Option<(String, String)> = None;
        loop {
            let mut call = params.clone();
            call.insert(
                "system_prompt".into(),
                planner_system_prompt(&params, system.as_deref()),
            );
            for key in ["planner_prompt", "reflect_prompt"] {
                call.entry(key.to_owned())
                    .or_insert_with(|| prompt(key).to_owned());
            }
            call.insert("user_prompt".into(), question.clone());
            call.insert("tools_prompt".into(), tools.clone());
            let template = if done.blocks.is_empty() {
                call.get("planner_prompt_template")
                    .cloned()
                    .unwrap_or_else(|| prompt("planner_prompt_template").to_owned())
            } else {
                call.insert("steps".into(), done.plan.join(", "));
                call.insert("completed_steps".into(), done.blocks.join(", "));
                call.get("planner_with_history_template")
                    .cloned()
                    .unwrap_or_else(|| prompt("planner_with_history_template").to_owned())
            };
            call.insert("prompt".into(), substitute(&template, &call));
            call.entry("no_escape_params".into())
                .or_insert_with(|| "tool_configs,_tools".to_owned());
            let words = self.planner_says(&model_id, style, &call, run, (marker, doc))?;
            match read(&words).map_err(failed)? {
                Plan::Result(result) => return self.finish_plan(&turn, &result, &executor_memory),
                Plan::Steps(steps) => done.plan = steps,
            }
            if done.executed >= max {
                let text = format!(
                    "Max Steps Limit ({max}) Reached. Use memory_id with same task to restart. \n Last executed step: {}, \n Last executed step result: {}",
                    done.last_step, done.last_result
                );
                return self.finish_plan(&turn, &text, &executor_memory);
            }
            let step = done.plan.first().cloned().unwrap_or_default();
            done.executed = done.executed.saturating_add(1);
            let mut exec = Params::new();
            exec.insert("question".into(), step.clone());
            exec.insert("prompt".into(), step.clone());
            let own = params
                .get("executor_system_prompt")
                .cloned()
                .unwrap_or_else(|| prompt("executor_system_prompt").to_owned());
            exec.insert(
                "system_prompt".into(),
                if params.get("inject_datetime").map(String::as_str) == Some("true") {
                    format!(
                        "{own}\n\nCurrent date and time: {}",
                        crate::knn_model_doc::iso(super::now_millis())
                    )
                } else {
                    own
                },
            );
            exec.insert(
                "max_iteration".into(),
                params
                    .get("executor_max_iterations")
                    .cloned()
                    .unwrap_or_else(|| DEFAULT_EXECUTOR_ITERATIONS.to_owned()),
            );
            exec.insert(
                "message_history_limit".into(),
                params
                    .get("executor_message_history_limit")
                    .cloned()
                    .unwrap_or_else(|| DEFAULT_EXECUTOR_HISTORY.to_owned()),
            );
            if let Some((memory, _)) = &executor_memory {
                exec.insert("memory_id".into(), memory.clone());
            }
            run.chain.push(executor_id.clone());
            let out = self.chat(&executor, &exec, run, req, marker, doc);
            run.chain.pop();
            let (result, memory) = read_output(&out?);
            if memory.is_some() {
                executor_memory = memory;
            }
            let (block, answer, shown) = step_blocks(done.executed, &step, &result);
            done.blocks.push(block.clone());
            done.blocks.push(answer.clone());
            done.last_step = block;
            done.last_result = answer;
            self.trace_step(&mut turn, &step, &shown, ORIGIN)?;
            if done.executed >= max {
                let text = format!(
                    "Max Steps Limit ({max}) Reached. Use memory_id with same task to restart. \n Last executed step: {}, \n Last executed step result: {}",
                    done.last_step, done.last_result
                );
                return self.finish_plan(&turn, &text, &executor_memory);
            }
        }
    }

    /// `(name, description)` of each tool of `agent`: its own description, else the registry's.
    fn tool_descriptions(&self, agent: &Map<String, Value>) -> Vec<(String, String)> {
        let registry = super::tools::registry();
        agent
            .get("tools")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_object)
            .map(|spec| {
                let kind = type_of(spec);
                let described = spec.get("description").map(text).or_else(|| {
                    registry
                        .iter()
                        .find(|t| t.get("name").and_then(Value::as_str) == Some(kind.as_str()))
                        .and_then(|t| t.get("description").map(text))
                });
                (tool_name(spec), described.unwrap_or_default())
            })
            .collect()
    }

    /// One call of the planner model: what it said in words.
    fn planner_says(
        &self,
        model_id: &str,
        style: Style,
        call: &Params,
        run: &mut Run,
        (marker, doc): (&mut [u8], &mut [u8]),
    ) -> Result<String, RestError> {
        run.call()?;
        run.spend(call.values().map(String::as_str))?;
        let parameters: Map<String, Value> = call
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        let mut body = Map::new();
        body.insert("parameters".into(), Value::Object(parameters));
        let out = self.predict_inner(model_id, &body, marker, doc)?;
        run.spend([out.as_str()])?;
        let answer: Value =
            serde_json::from_str(&out).map_err(|_| failed("the model's answer is not JSON"))?;
        let data = answer
            .pointer("/inference_results/0/output/0/dataAsMap")
            .unwrap_or(&Value::Null);
        match parse(style, data).map_err(failed)? {
            Reply::Text(words) => Ok(words),
            Reply::Tool(_) => Err(failed("the planner asked for a tool")),
        }
    }

    fn finish_plan(
        &self,
        turn: &super::agent_turn::Turn,
        result: &str,
        executor: &Option<(String, String)>,
    ) -> Result<Value, RestError> {
        self.close_turn(turn, result)?;
        let mut output = vec![
            json!({"name": "memory_id", "result": turn.memory}),
            json!({"name": "parent_interaction_id", "result": turn.parent}),
        ];
        if let Some((memory, parent)) = executor {
            output.push(json!({"name": "executor_agent_memory_id", "result": memory}));
            output.push(json!({"name": "executor_agent_parent_interaction_id", "result": parent}));
        }
        output.push(json!({"name": "response", "dataAsMap": {"response": result}}));
        Ok(json!({"inference_results": [{"output": output}]}))
    }
}

/// What the plan has done so far.
#[derive(Default)]
struct Done {
    plan: Vec<String>,
    blocks: Vec<String>,
    executed: usize,
    last_step: String,
    last_result: String,
}

/// An executor run's answer, and its memory and turn when it wrote one.
fn read_output(out: &Value) -> (String, Option<(String, String)>) {
    let items = out
        .pointer("/inference_results/0/output")
        .and_then(Value::as_array);
    let mut result = String::new();
    let (mut memory, mut parent) = (None, None);
    for item in items.into_iter().flatten() {
        let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
        match name {
            "memory_id" => memory = item.get("result").map(text),
            "parent_interaction_id" => parent = item.get("result").map(text),
            "response" => {
                result = item
                    .pointer("/dataAsMap/response")
                    .map(text)
                    .unwrap_or_default();
            }
            _ => {}
        }
    }
    (result, memory.zip(parent))
}
