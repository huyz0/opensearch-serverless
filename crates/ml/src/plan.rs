//! What a `plan_execute_and_reflect` agent says to its planner model and how it reads the
//! plan back: the prompts, the planner's system prompt rebuilt around the parameters that
//! override a part of it, the tool list, and the planner's JSON answer. No I/O: the runner in
//! `oss-node` makes the calls.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde_json::Value;

const PROMPTS: &str = include_str!("plan_prompts.json");

/// The default `max_steps`.
pub const DEFAULT_MAX_STEPS: usize = 20;
/// The default `executor_max_iterations`.
pub const DEFAULT_EXECUTOR_ITERATIONS: &str = "20";
/// The default `executor_message_history_limit`.
pub const DEFAULT_EXECUTOR_HISTORY: &str = "10";
/// The origin of a step's trace.
pub const ORIGIN: &str = "PlanExecuteReflect Agent";

fn prompts() -> &'static BTreeMap<String, String> {
    static PARSED: OnceLock<BTreeMap<String, String>> = OnceLock::new();
    PARSED.get_or_init(|| serde_json::from_str(PROMPTS).unwrap_or_default())
}

/// The default prompt called `key`.
#[must_use]
pub fn prompt(key: &str) -> &'static str {
    prompts().get(key).map_or("", String::as_str)
}

fn set<'a>(params: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    params
        .get(key)
        .map(String::as_str)
        .filter(|v| !v.is_empty())
}

/// The planner's system prompt: `given` (or the default), rebuilt around the prefix, result and
/// rules parameters when any is set.
#[must_use]
pub fn planner_system_prompt(params: &BTreeMap<String, String>, given: Option<&str>) -> String {
    let base = given
        .filter(|g| !g.is_empty())
        .unwrap_or_else(|| prompt("planner_system_prompt"));
    let prefix = set(params, "planner_system_prompt_prefix");
    let result = set(params, "result_expand_and_override");
    let rules = set(params, "important_rules_expand");
    if prefix.is_none() && result.is_none() && rules.is_none() {
        return base.to_owned();
    }
    format!(
        "{}\n{}\n{}{}{}{}\n",
        prefix.unwrap_or_else(|| prompt("planner_header")),
        prompt("planner_core"),
        prompt("format_head"),
        result.unwrap_or_else(|| prompt("format_result")),
        prompt("format_tail"),
        rules.unwrap_or("")
    )
}

/// The tools an agent has, as the planner is told of them: `(name, description)` each.
#[must_use]
pub fn tools_prompt(tools: &[(String, String)]) -> String {
    let mut out = String::from(
        "In this environment, you have access to the tools listed below. Use these tools to create your plan, and do not reference or use any tools not listed here.\n",
    );
    for (n, (name, description)) in tools.iter().enumerate() {
        out.push_str(&format!(
            "Tool {} - {name}: {description}\n\n",
            n.saturating_add(1)
        ));
    }
    out.push_str(
        "No other tools are available. Do not invent tools. Only use tools to create the plan.\n\n",
    );
    out
}

/// `template` with every `${parameters.<key>}` replaced by the parameter's value.
#[must_use]
pub fn substitute(template: &str, params: &BTreeMap<String, String>) -> String {
    let mut out = template.to_owned();
    for (k, v) in params {
        out = out.replace(&format!("${{parameters.{k}}}"), v);
    }
    out
}

/// What the planner decided.
#[derive(Debug, PartialEq, Eq)]
pub enum Plan {
    /// The task is done: the result.
    Result(String),
    /// The steps still to run, the first next.
    Steps(Vec<String>),
}

/// The planner's `text` read as a plan: JSON, possibly inside a markdown fence.
///
/// # Errors
///
/// Stock's text when the answer is not JSON, names neither `steps` nor `result`, or names no
/// step and no result.
pub fn read(text: &str) -> Result<Plan, String> {
    let mut t = text.trim();
    if let Some(at) = t.find("```json") {
        let from = at.saturating_add("```json".len());
        let rest = t.get(from..).unwrap_or_default();
        t = rest
            .find("```")
            .map_or(rest, |e| rest.get(..e).unwrap_or(rest))
            .trim();
    }
    let parsed: Value = serde_json::from_str(t)
        .ok()
        .filter(Value::is_object)
        .ok_or("Failed to parse LLM output due to invalid JSON")?;
    if parsed.get("steps").is_none() && parsed.get("result").is_none() {
        return Err("Missing required fields 'steps' and 'result' in JSON response".to_owned());
    }
    if let Some(r) = parsed.get("result").filter(|r| !r.is_null()) {
        let text = r.as_str().map_or_else(|| r.to_string(), str::to_owned);
        if !text.is_empty() {
            return Ok(Plan::Result(text));
        }
    }
    let steps: Vec<String> = parsed
        .get("steps")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|s| s.as_str().map_or_else(|| s.to_string(), str::to_owned))
        .collect();
    if steps.is_empty() {
        return Err("The planner returned no steps and no result".to_owned());
    }
    Ok(Plan::Steps(steps))
}

/// The two blocks a finished step adds to the planner's history: the step, and its result.
#[must_use]
pub fn step_blocks(n: usize, step: &str, result: &str) -> (String, String, String) {
    let block = format!("\n<step-{n}>\n{step}\n</step-{n}>\n");
    let text = format!("{result}\n<step-traces>\n\n</step-traces>\n");
    let answer = format!("\n<step-{n}-result>\n{text}\n</step-{n}-result>\n");
    (block, answer, text)
}

#[cfg(test)]
mod tests;
