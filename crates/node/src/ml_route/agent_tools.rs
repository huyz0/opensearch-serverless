//! The tools a `flow` agent runs: a model, a search, another agent, and the scratch pad.
//! Every other tool answers 501 until the slice that serves it.

use std::collections::BTreeMap;

use oss_ml::flow::{search_input, text};
use oss_rest::{Request, RestError};
use serde_json::{Map, Value};

use super::agent_run::{MAX_DEPTH, Run};
use super::{MlService, bad, refuse};

/// The most hits one search tool call may ask for.
const MAX_HITS: u64 = 100;

type Params = BTreeMap<String, String>;

fn required<'a>(params: &'a Params, key: &str, missing: &str) -> Result<&'a str, RestError> {
    params
        .get(key)
        .map(String::as_str)
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| bad(missing))
}

impl MlService {
    /// Runs one tool of type `kind`: its answer as text.
    pub(super) fn run_tool(
        &self,
        kind: &str,
        params: &Params,
        run: &mut Run,
        req: &mut Request<'_>,
        (marker, doc): (&mut [u8], &mut [u8]),
    ) -> Result<String, RestError> {
        match kind {
            "MLModelTool" => self.model_tool(params, run, marker, doc),
            "SearchIndexTool" => self.search_tool(params, run),
            "AgentTool" => self.agent_tool(params, run, req, (marker, doc)),
            "WriteToScratchPadTool" => {
                let notes = params.get("notes").ok_or_else(|| {
                    bad("Parameter 'notes' is required for WriteToScratchPadTool.")
                })?;
                // ALLOC: the notes echoed once, bounded by the request.
                Ok(format!("Wrote to scratchpad: {notes}"))
            }
            "ReadFromScratchPadTool" => Ok("Scratchpad is empty.".to_owned()),
            other => Err(refuse(
                501,
                "not_implemented",
                // ALLOC: error path; one message.
                format!("Tool {other} is not supported"),
            )),
        }
    }

    fn model_tool(
        &self,
        params: &Params,
        run: &mut Run,
        marker: &mut [u8],
        doc: &mut [u8],
    ) -> Result<String, RestError> {
        let id = required(params, "model_id", "Model ID can't be null or empty")?;
        let field = params
            .get("response_field")
            .map_or("response", String::as_str);
        run.call()?;
        run.spend(params.values().map(String::as_str))?;
        let mut body = Map::new();
        // ALLOC: the tool's parameters once, bounded by the request and the agent document.
        body.insert(
            "parameters".to_owned(),
            Value::Object(
                params
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect(),
            ),
        );
        let out = self.predict_inner(id, &body, marker, doc)?;
        let answer = match serde_json::from_str::<Value>(&out) {
            Ok(v) => v
                .pointer("/inference_results/0/output/0/dataAsMap")
                .map_or_else(
                    || out.clone(),
                    |data| match data.get(field) {
                        Some(Value::String(s)) => s.clone(),
                        Some(other) => other.to_string(),
                        None => data.to_string(),
                    },
                ),
            Err(_) => out,
        };
        run.spend([answer.as_str()])?;
        Ok(answer)
    }

    fn search_tool(&self, params: &Params, run: &mut Run) -> Result<String, RestError> {
        let (index, body) = search_input(params.get("input").map(String::as_str)).map_err(bad)?;
        if body
            .get("size")
            .and_then(Value::as_u64)
            .is_some_and(|n| n > MAX_HITS)
        {
            return Err(bad(format!(
                "The search tool returns at most {MAX_HITS} hits a call"
            )));
        }
        let search = self.search.as_ref().ok_or_else(|| {
            refuse(
                501,
                "not_implemented",
                "this node has no search source for the search tool",
            )
        })?;
        run.call()?;
        run.spend([index.as_str()])?;
        let found = search.search(std::slice::from_ref(&index), &body)?;
        let mut out = String::new();
        for hit in found
            .pointer("/hits/hits")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let score = match hit.get("_score") {
                Some(Value::Number(n)) => n.to_string(),
                _ => "NaN".to_owned(),
            };
            let part = |key: &str| oss_ml::flow::gson(hit.get(key).unwrap_or(&Value::Null));
            out.push_str(&format!(
                "{{\"_index\":{},\"_source\":{},\"_id\":{},\"_score\":{score}",
                part("_index"),
                part("_source"),
                part("_id")
            ));
            out.push_str("}\n");
        }
        run.spend([out.as_str()])?;
        Ok(out)
    }

    fn agent_tool(
        &self,
        params: &Params,
        run: &mut Run,
        req: &mut Request<'_>,
        (marker, doc): (&mut [u8], &mut [u8]),
    ) -> Result<String, RestError> {
        let id = required(params, "agent_id", "Agent ID cannot be null or empty")?;
        if run.chain.iter().any(|c| c == id) || run.chain.len() >= MAX_DEPTH {
            return Err(bad(format!(
                "Agent [{id}] is called by itself or through more than {MAX_DEPTH} agents"
            )));
        }
        let out = self.run_agent(id, params, run, req, (marker, doc))?;
        let first = out.pointer("/inference_results/0/output/0");
        Ok(match first.and_then(|f| f.get("result")) {
            Some(r) => text(r),
            None => first.map(|f| f.to_string()).unwrap_or_default(),
        })
    }
}
