//! docs/specs/ml-commons slice 5d: `agents/{id}/_execute` for `conversational` agents: the
//! chat model, the tools it asks for, the conversation it is written to, and the bounds.

use std::sync::{Arc, Mutex};

use oss_node::ml_route::{AgentLimits, MemoryStore};
use oss_rest::{Request, RestError};
use serde_json::{Value, json};

use super::ml_agent_run::{Rig, agent_of, call, ok, refused, rig_with};
use super::ml_predict::Fixture;

pub(super) const OPENAI: &str = "openai/v1/chat/completions";

/// Documents in memory: `(index, id, source)` in write order.
#[derive(Default)]
pub(super) struct Docs(pub(super) Mutex<Vec<(String, String, Value)>>);

impl MemoryStore for Docs {
    fn ensure(&self, _: &mut Request<'_>, _: &str, _: &Value) -> Result<(), RestError> {
        Ok(())
    }

    fn put(&self, index: &str, id: Option<&str>, source: &Value) -> Result<String, RestError> {
        let mut docs = self.0.lock().unwrap();
        let id = id.map_or_else(|| format!("d{}", docs.len()), str::to_owned);
        docs.retain(|(i, d, _)| !(i == index && *d == id));
        docs.push((index.to_owned(), id.clone(), source.clone()));
        Ok(id)
    }

    fn delete(&self, _: &str, _: &[String]) -> Result<(), RestError> {
        Ok(())
    }

    fn exists(&self, index: &str) -> Result<bool, RestError> {
        Ok(self.0.lock().unwrap().iter().any(|(i, ..)| i == index))
    }

    fn search(&self, index: &str, body: &Value) -> Result<Value, RestError> {
        let q = &body["query"];
        let ids: Option<Vec<&str>> = q["ids"]["values"]
            .as_array()
            .map(|v| v.iter().filter_map(Value::as_str).collect());
        let term = q["bool"]["filter"][0]["term"]["memory_id"].as_str();
        let no_trace = q["bool"]["must_not"][0]["exists"]["field"] == "trace_number";
        let mut hits: Vec<Value> = self
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|(i, id, s)| {
                i == index
                    && ids.as_ref().is_none_or(|v| v.contains(&id.as_str()))
                    && term.is_none_or(|t| s["memory_id"] == t)
                    && !(no_trace && !s["trace_number"].is_null())
            })
            .map(|(i, id, s)| json!({"_index": i, "_id": id, "_source": s}))
            .collect();
        if body["sort"][0]["create_time"]["order"] == "desc" {
            hits.reverse();
        }
        hits.truncate(body["size"].as_u64().map_or(usize::MAX, |n| n as usize));
        Ok(json!({"hits": {"hits": hits}}))
    }
}

/// A chat model that, until it has a tool's answer, asks for the tool `pad`; then answers.
fn chat_model() -> Fixture {
    Fixture::start(Box::new(|seen| {
        let body: Value = serde_json::from_str(&seen.body).unwrap();
        let messages = body["messages"].as_array().unwrap();
        let answered = messages.iter().any(|m| m["role"] == "tool");
        if answered || body["tools"].as_array().is_none_or(Vec::is_empty) {
            let reply =
                json!({"choices": [{"message": {"role": "assistant", "content": "all done"}}]});
            return (200, reply.to_string());
        }
        let asks = json!({"choices": [{"message": {"role": "assistant", "content": null,
            "tool_calls": [{"id": "c1", "type": "function",
                "function": {"name": "pad", "arguments": "{\"notes\":\"hello\"}"}}]}}]});
        (200, asks.to_string())
    }))
}

/// A chat model that never stops asking for tools.
fn eager_model() -> Fixture {
    Fixture::start(Box::new(|_| {
        let asks = json!({"choices": [{"message": {"role": "assistant", "content": null,
            "tool_calls": [{"id": "c", "type": "function",
                "function": {"name": "pad", "arguments": "{\"notes\":\"n\"}"}}]}}]});
        (200, asks.to_string())
    }))
}

pub(super) fn chat_llm(r: &Rig, port: u16) -> String {
    llm_reading(r, port, "question")
}

/// A chat model whose user message is the parameter `field`.
pub(super) fn llm_reading(r: &Rig, port: u16, field: &str) -> String {
    let connector = json!({"name": "c", "description": "d", "version": "1", "protocol": "http",
        "parameters": {"endpoint": format!("127.0.0.1:{port}"), "model": "m"},
        "credential": {"api_key": "k"},
        "actions": [{"action_type": "predict", "method": "POST",
            "url": "http://${parameters.endpoint}/chat", "headers": {"x": "y"},
            "request_body": "{\"model\":\"${parameters.model}\",\"messages\":[{\"role\":\"system\",\"content\":\"${parameters.system_prompt}\"},${parameters._chat_history:-}{\"role\":\"user\",\"content\":\"${parameters.FIELD}\"}${parameters._interactions:-}]${parameters.tool_configs:-}}".replace("FIELD", field)}]});
    let c = ok(&call(r, "POST", "connectors/_create", Some(&connector)))["connector_id"]
        .as_str()
        .unwrap()
        .to_owned();
    ok(&call(
        r,
        "POST",
        "models/_register",
        Some(&json!({"name": "m", "function_name": "remote", "connector_id": c})),
    ))["model_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn chat_agent(r: &Rig, model: &str, memory: bool, tool_type: &str) -> String {
    let mut def = json!({"name": "a", "type": "conversational", "description": "d",
        "llm": {"model_id": model, "parameters": {"max_iteration": "5"}},
        "parameters": {"_llm_interface": OPENAI},
        "tools": [{"type": tool_type, "name": "pad", "description": "writes notes"}]});
    if memory {
        def["memory"] = json!({"type": "conversation_index"});
    }
    agent_of(r, &def)
}

pub(super) fn execute(r: &Rig, id: &str, params: &Value) -> super::support::Reply {
    call(
        r,
        "POST",
        &format!("agents/{id}/_execute"),
        Some(&json!({"parameters": params})),
    )
}

pub(super) fn answer(out: &Value) -> &Value {
    let items = out["inference_results"][0]["output"].as_array().unwrap();
    &items.last().unwrap()["dataAsMap"]["response"]
}

pub(super) fn rig(model: &Fixture, limits: AgentLimits, docs: Option<Arc<Docs>>) -> (Rig, String) {
    let memory = docs.map(|d| d as Arc<dyn MemoryStore>);
    let r = rig_with(model.port, limits, false, memory);
    let id = chat_llm(&r, model.port);
    (r, id)
}

#[test]
fn the_model_asks_for_a_tool_and_answers_with_its_result() {
    let f = chat_model();
    let (r, m) = rig(&f, AgentLimits::default(), None);
    let id = chat_agent(&r, &m, false, "WriteToScratchPadTool");
    let out = ok(&execute(&r, &id, &json!({"question": "note hello"})));
    assert_eq!(answer(&out), "all done", "{out}");
    let seen = f.requests();
    assert_eq!(seen.len(), 2);
    assert!(
        seen[0].body.contains("\"name\": \"pad\""),
        "{}",
        seen[0].body
    );
    assert!(seen[0].body.contains("You are a helpful assistant."));
    assert!(
        seen[1].body.contains("\"tool_call_id\":\"c1\""),
        "{}",
        seen[1].body
    );
    assert!(
        seen[1].body.contains("Wrote to scratchpad: hello"),
        "{}",
        seen[1].body
    );
}

#[test]
fn a_conversation_is_written_and_its_history_goes_to_the_next_question() {
    let f = chat_model();
    let docs = Arc::new(Docs::default());
    let (r, m) = rig(&f, AgentLimits::default(), Some(Arc::clone(&docs)));
    let id = chat_agent(&r, &m, true, "WriteToScratchPadTool");
    let out = ok(&execute(&r, &id, &json!({"question": "first"})));
    let items = out["inference_results"][0]["output"].as_array().unwrap();
    let names: Vec<&str> = items.iter().map(|i| i["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        ["memory_id", "parent_interaction_id", "response"],
        "{out}"
    );
    let memory = items[0]["result"].as_str().unwrap().to_owned();
    let parent = items[1]["result"].as_str().unwrap().to_owned();
    {
        let all = docs.0.lock().unwrap();
        let of = |index: &str| all.iter().filter(|(i, ..)| i == index).count();
        assert_eq!(of(".plugins-ml-memory-meta"), 1);
        // The turn and three steps: the tool request, the tool, the answer.
        assert_eq!(of(".plugins-ml-memory-message"), 4);
        let turn = all.iter().find(|(_, id, _)| *id == parent).unwrap();
        assert_eq!(turn.2["input"], "first");
        assert_eq!(turn.2["response"], "all done");
        let steps: Vec<&Value> = all
            .iter()
            .filter(|(_, _, s)| s["parent_message_id"] == parent.as_str())
            .map(|(_, _, s)| s)
            .collect();
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[1]["origin"], "pad");
        assert_eq!(steps[2]["trace_number"], 3);
    }
    let again = ok(&execute(
        &r,
        &id,
        &json!({"question": "second", "memory_id": memory}),
    ));
    assert_eq!(answer(&again), "all done");
    let last = f.requests().pop().unwrap().body;
    assert!(last.contains("\"content\":\"first\""), "{last}");
    assert!(
        last.contains("\"role\":\"assistant\",\"content\":\"all done\""),
        "{last}"
    );
    let missing = execute(&r, &id, &json!({"question": "q", "memory_id": "nope"}));
    assert_eq!(missing.status, 404, "{}", missing.text());
}

#[test]
fn an_agent_without_a_served_interface_or_a_question_is_refused() {
    let f = chat_model();
    let (r, m) = rig(&f, AgentLimits::default(), None);
    let id = chat_agent(&r, &m, false, "WriteToScratchPadTool");
    let r1 = execute(&r, &id, &json!({}));
    assert_eq!(r1.status, 400, "{}", r1.text());
    let r2 = execute(
        &r,
        &id,
        &json!({"question": "q", "_llm_interface": "other"}),
    );
    assert_eq!(r2.status, 501, "{}", r2.text());
    assert!(r2.text().contains("only supported with _llm_interface"));
    assert!(f.requests().is_empty());
}

#[test]
fn a_model_that_never_stops_is_stopped_by_the_iteration_bound() {
    let f = eager_model();
    let (r, m) = rig(&f, AgentLimits::default(), None);
    let id = chat_agent(&r, &m, false, "WriteToScratchPadTool");
    let out = ok(&execute(
        &r,
        &id,
        &json!({"question": "q", "max_iteration": "3"}),
    ));
    assert_eq!(
        answer(&out),
        "Agent reached maximum iterations (3) without completing the task",
        "{out}"
    );
    // The model is asked once a round; the last round's tool request ends the run.
    assert_eq!(f.requests().len(), 2);
}

#[test]
fn the_runs_call_and_token_bounds_refuse_with_their_own_text() {
    let f = eager_model();
    let limits = AgentLimits {
        max_calls: 2,
        ..AgentLimits::default()
    };
    let (r, m) = rig(&f, limits, None);
    let id = chat_agent(&r, &m, false, "WriteToScratchPadTool");
    let out = execute(&r, &id, &json!({"question": "q"}));
    refused(&out, 429, "The agent run passed its limit of 2 tool calls");
    let limits = AgentLimits {
        max_tokens: 10,
        ..AgentLimits::default()
    };
    let (r, m) = rig(&f, limits, None);
    let id = chat_agent(&r, &m, false, "WriteToScratchPadTool");
    let out = execute(&r, &id, &json!({"question": "q"}));
    refused(&out, 429, "The agent run passed its limit of 10 tokens");
}

#[test]
fn a_tool_that_fails_is_told_to_the_model_and_the_run_goes_on() {
    let f = chat_model();
    let (r, m) = rig(&f, AgentLimits::default(), None);
    let id = chat_agent(&r, &m, false, "VisualizationTool");
    let out = ok(&execute(&r, &id, &json!({"question": "q"})));
    assert_eq!(answer(&out), "all done");
    let second = f.requests().pop().unwrap().body;
    assert!(
        second.contains("Tool pad failed: Tool VisualizationTool is not supported"),
        "{second}"
    );
}

#[test]
fn an_index_mapping_call_without_an_index_is_noted_and_the_model_asks_again() {
    let f = eager_model();
    let (r, m) = rig(&f, AgentLimits::default(), None);
    let id = chat_agent(&r, &m, false, "IndexMappingTool");
    let out = ok(&execute(
        &r,
        &id,
        &json!({"question": "q", "max_iteration": "4"}),
    ));
    assert!(
        answer(&out)
            .as_str()
            .unwrap()
            .starts_with("Agent reached maximum iterations (4)")
    );
    let last = f.requests().pop().unwrap().body;
    assert!(last.contains("\"tool_calls\""), "{last}");
    assert!(!last.contains("\"role\":\"tool\""), "{last}");
}

#[test]
fn an_agent_may_list_as_many_tools_as_its_steps_and_no_more() {
    let f = chat_model();
    let limits = AgentLimits {
        max_steps: 1,
        ..AgentLimits::default()
    };
    let (r, m) = rig(&f, limits, None);
    let id = chat_agent(&r, &m, false, "WriteToScratchPadTool");
    let out = ok(&execute(&r, &id, &json!({"question": "note hello"})));
    assert_eq!(answer(&out), "all done", "{out}");
    let two = agent_of(
        &r,
        &json!({"name": "b", "type": "conversational", "description": "d",
            "llm": {"model_id": m, "parameters": {"max_iteration": "5"}},
            "parameters": {"_llm_interface": OPENAI},
            "tools": [{"type": "WriteToScratchPadTool", "name": "pad"},
                      {"type": "ReadFromScratchPadTool", "name": "read"}]}),
    );
    refused(
        &execute(&r, &two, &json!({"question": "q"})),
        400,
        "The agent lists 2 tools, over the limit of 1 steps",
    );
}
