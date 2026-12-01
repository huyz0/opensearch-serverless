//! docs/specs/ml-commons slice 5b: `agents/{id}/_execute` for flow agents, the tools a flow
//! runs, and the bounds of a run.

use crate::support;

use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_mem::MemoryBudget;
use oss_ml::connector::Trusted;
use oss_node::ad_route::WindowSearch;
use oss_node::ml_route::{AgentLimits, Limits, MemoryStore, MlService, Outbound, Policy, routes};
use oss_node::notifications_route::{EgressPolicy, system_lookup};
use oss_rest::{RestError, Router, Server};
use serde_json::{Value, json};

use super::ml_predict::Fixture;

const BUF: usize = 1 << 16;

/// A search that answers one canned page and remembers what it was asked.
struct Canned(Mutex<Vec<(Vec<String>, Value)>>);

impl WindowSearch for Canned {
    fn search(&self, indices: &[String], body: &Value) -> Result<Value, RestError> {
        self.0
            .lock()
            .unwrap()
            .push((indices.to_vec(), body.clone()));
        Ok(json!({"hits": {"hits": [
            {"_index": "logs", "_id": "1", "_score": 1.5, "_source": {"msg": "a<b"}},
            {"_index": "logs", "_id": "2", "_score": null, "_source": {"msg": "c"}},
        ]}}))
    }
}

pub(super) struct Rig {
    server: Server,
    store: Arc<Emulator>,
    asked: Arc<Canned>,
}

fn rig(port: u16, limits: AgentLimits, search: bool) -> Rig {
    rig_with(port, limits, search, None)
}

pub(super) fn rig_with(
    port: u16,
    limits: AgentLimits,
    search: bool,
    memory: Option<Arc<dyn MemoryStore>>,
) -> Rig {
    rig_ports(vec![port], limits, search, memory)
}

/// A rig whose outbound calls may reach any of `ports`.
pub(super) fn rig_ports(
    ports: Vec<u16>,
    limits: AgentLimits,
    search: bool,
    memory: Option<Arc<dyn MemoryStore>>,
) -> Rig {
    let store = Arc::new(Emulator::new(1 << 28, 5));
    let blobs = Arc::clone(&store) as Arc<dyn BlobStore>;
    let policy = Policy {
        egress: EgressPolicy {
            allow_private: true,
            ports,
            deny_hosts: Vec::new(),
        },
        allow_http: true,
    };
    let asked = Arc::new(Canned(Mutex::new(Vec::new())));
    let mut service = MlService::new(&blobs, "", BUF)
        .with_trusted(Trusted::parse(r"^http://127\.0\.0\.1:\d+/.*$").unwrap())
        .with_outbound(Outbound::new(system_lookup(), policy, Limits::default()))
        .with_cache_ttl(Duration::from_secs(30))
        .with_agent_limits(limits);
    if let Some(memory) = memory {
        service = service.with_memory(memory);
    }
    if search {
        service = service.with_search(Arc::clone(&asked) as _);
    }
    let router = routes(Router::new(), &Arc::new(service)).expect("routes");
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let budget = MemoryBudget::new(&support::budget_config());
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    Rig {
        server,
        store,
        asked,
    }
}

pub(super) fn call(r: &Rig, method: &str, path: &str, body: Option<&Value>) -> support::Reply {
    let bytes = body.map(Value::to_string);
    support::request(
        r.server.local_addr(),
        method,
        &format!("/_plugins/_ml/{path}"),
        bytes.as_deref().map(str::as_bytes),
    )
}

pub(super) fn ok(reply: &support::Reply) -> Value {
    assert_eq!(reply.status, 200, "{}", reply.text());
    serde_json::from_str(&reply.text()).unwrap()
}

pub(super) fn refused(reply: &support::Reply, status: u16, reason: &str) {
    assert_eq!(reply.status, status, "{}", reply.text());
    let e: Value = serde_json::from_str(&reply.text()).unwrap();
    assert_eq!(e["error"]["reason"], reason, "{e}");
}

/// A remote model whose connector sends `input` and the previous tool's answer.
fn model(r: &Rig, port: u16) -> String {
    let connector = json!({"name": "c", "description": "d", "version": "1", "protocol": "http",
        "parameters": {"endpoint": format!("127.0.0.1:{port}")},
        "credential": {"api_key": "k"},
        "actions": [{"action_type": "predict", "method": "POST",
            "url": "http://${parameters.endpoint}/json",
            "headers": {"x": "y"},
            "request_body": "{\"input\":\"${parameters.input}\"}"}]});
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

pub(super) fn agent_of(r: &Rig, def: &Value) -> String {
    ok(&call(r, "POST", "agents/_register", Some(def)))["agent_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

pub(super) fn agent(r: &Rig, tools: &Value) -> String {
    let made = call(
        r,
        "POST",
        "agents/_register",
        Some(&json!({"name": "a", "type": "flow", "description": "d", "tools": tools})),
    );
    ok(&made)["agent_id"].as_str().unwrap().to_owned()
}

pub(super) fn run(r: &Rig, id: &str, params: &Value) -> support::Reply {
    call(
        r,
        "POST",
        &format!("agents/{id}/_execute"),
        Some(&json!({"parameters": params})),
    )
}

fn echo() -> Fixture {
    Fixture::start(Box::new(|seen| {
        (200, format!(r#"{{"echo":{:?}}}"#, seen.body))
    }))
}

#[test]
fn a_flow_runs_its_tools_in_turn_and_answers_the_last() {
    let f = echo();
    let r = rig(f.port, AgentLimits::default(), true);
    let m = model(&r, f.port);
    let id = agent(
        &r,
        &json!([
            {"type": "WriteToScratchPadTool", "name": "first", "parameters": {"notes": "n1"}},
            {"type": "MLModelTool", "name": "ask", "parameters": {"model_id": m, "response_field": "echo"}},
        ]),
    );
    let out = ok(&run(&r, &id, &json!({"input": "hi"})));
    let item = &out["inference_results"][0]["output"][0];
    assert_eq!(item["name"], "ask", "{out}");
    assert!(item["result"].as_str().unwrap().contains("hi"), "{out}");
    assert_eq!(
        out["inference_results"][0]["output"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn a_tool_that_asks_to_be_shown_is_in_the_answer_and_a_lone_tool_is_named_response() {
    let r = rig(1, AgentLimits::default(), false);
    let two = agent(
        &r,
        &json!([
            {"type": "WriteToScratchPadTool", "name": "w", "parameters": {"notes": "x"},
             "include_output_in_agent_response": true},
            {"type": "ReadFromScratchPadTool", "name": "r"},
        ]),
    );
    let out = ok(&run(&r, &two, &json!({})));
    assert_eq!(
        out["inference_results"][0]["output"],
        json!([{"name": "w", "result": "Wrote to scratchpad: x"},
               {"name": "r", "result": "Scratchpad is empty."}])
    );
    let one = agent(&r, &json!([{"type": "ReadFromScratchPadTool"}]));
    let out = ok(&run(&r, &one, &json!({})));
    assert_eq!(
        out["inference_results"][0]["output"],
        json!([{"name": "response", "result": "Scratchpad is empty."}])
    );
}

#[test]
fn the_search_tool_searches_and_prints_each_hit_on_a_line() {
    let r = rig(1, AgentLimits::default(), true);
    let id = agent(&r, &json!([{"type": "SearchIndexTool"}]));
    let input = json!({"index": "logs", "query": {"query": {"match_all": {}}}}).to_string();
    let out = ok(&run(&r, &id, &json!({"input": input})));
    let text = out["inference_results"][0]["output"][0]["result"]
        .as_str()
        .unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert_eq!(
        lines[0],
        r#"{"_index":"logs","_source":{"msg":"a\u003cb"},"_id":"1","_score":1.5}"#
    );
    assert!(lines[1].ends_with(r#""_score":NaN}"#), "{text}");
    let asked = r.asked.0.lock().unwrap();
    assert_eq!(asked[0].0, vec!["logs".to_owned()]);
    assert_eq!(asked[0].1, json!({"query": {"match_all": {}}}));
}

#[test]
fn the_search_tool_refuses_a_bad_input_a_big_size_and_a_node_without_search() {
    let r = rig(1, AgentLimits::default(), true);
    let id = agent(&r, &json!([{"type": "SearchIndexTool"}]));
    let r1 = run(&r, &id, &json!({}));
    assert_eq!(r1.status, 400);
    assert!(
        r1.text().contains("Missing: both 'index' and 'query'"),
        "{}",
        r1.text()
    );
    let big = json!({"index": "i", "query": {"size": 101}}).to_string();
    let r2 = run(&r, &id, &json!({"input": big}));
    assert_eq!(r2.status, 400);
    assert!(r2.text().contains("at most 100 hits"), "{}", r2.text());
    let bare = rig(1, AgentLimits::default(), false);
    let id = agent(&bare, &json!([{"type": "SearchIndexTool"}]));
    let ok_input = json!({"index": "i", "query": {}}).to_string();
    assert_eq!(run(&bare, &id, &json!({"input": ok_input})).status, 501);
}

#[test]
fn an_unknown_agent_an_unserved_type_and_an_unserved_tool_are_refused() {
    let r = rig(1, AgentLimits::default(), false);
    refused(
        &run(&r, "nope", &json!({})),
        404,
        "Failed to find agent with the provided agent id: nope",
    );
    let chat = ok(&call(
        &r,
        "POST",
        "agents/_register",
        Some(&json!({"name": "c", "type": "conversational", "llm": {"model_id": "m"}})),
    ))["agent_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(run(&r, &chat, &json!({})).status, 501);
    let listed = agent(&r, &json!([{"type": "ListIndexTool"}]));
    refused(
        &run(&r, &listed, &json!({})),
        501,
        "Tool ListIndexTool is not supported",
    );
}

#[test]
fn an_agent_that_reaches_itself_or_a_deep_chain_is_refused_and_a_nested_agent_answers() {
    let r = rig(1, AgentLimits::default(), false);
    let inner = agent(&r, &json!([{"type": "ReadFromScratchPadTool"}]));
    let outer = agent(&r, &json!([{"type": "AgentTool", "name": "sub"}]));
    let out = ok(&run(&r, &outer, &json!({"agent_id": inner})));
    assert_eq!(
        out["inference_results"][0]["output"][0]["result"],
        "Scratchpad is empty."
    );
    let me = run(&r, &outer, &json!({"agent_id": outer}));
    refused(
        &me,
        400,
        &format!("Agent [{outer}] is called by itself or through more than 10 agents"),
    );
    refused(
        &run(&r, &outer, &json!({})),
        400,
        "Agent ID cannot be null or empty",
    );
}

#[test]
fn a_run_past_its_steps_calls_or_tokens_is_refused_with_its_own_text() {
    let f = echo();
    let steps = rig(
        f.port,
        AgentLimits {
            max_steps: 1,
            ..AgentLimits::default()
        },
        false,
    );
    let id = agent(
        &steps,
        &json!([{"type": "ReadFromScratchPadTool", "name": "a"}, {"type": "ReadFromScratchPadTool", "name": "b"}]),
    );
    refused(
        &run(&steps, &id, &json!({})),
        400,
        "The agent lists 2 tools, over the limit of 1 steps",
    );
    let calls = rig(
        f.port,
        AgentLimits {
            max_calls: 1,
            ..AgentLimits::default()
        },
        false,
    );
    let m = model(&calls, f.port);
    let tool = |n: &str| json!({"type": "MLModelTool", "name": n, "parameters": {"model_id": m}});
    let id = agent(&calls, &json!([tool("a"), tool("b")]));
    refused(
        &run(&calls, &id, &json!({"input": "x"})),
        429,
        "The agent run passed its limit of 1 tool calls",
    );
    let tokens = rig(
        f.port,
        AgentLimits {
            max_tokens: 2,
            ..AgentLimits::default()
        },
        false,
    );
    let m = model(&tokens, f.port);
    let id = agent(
        &tokens,
        &json!([{"type": "MLModelTool", "parameters": {"model_id": m}}]),
    );
    refused(
        &run(&tokens, &id, &json!({"input": "a long enough question"})),
        429,
        "The agent run passed its limit of 2 tokens",
    );
}

#[test]
fn the_calls_of_nested_agents_count_against_the_one_run() {
    let r = rig(
        1,
        AgentLimits {
            max_calls: 1,
            ..AgentLimits::default()
        },
        true,
    );
    let input = json!({"index": "i", "query": {}}).to_string();
    let inner = agent(
        &r,
        &json!([{"type": "SearchIndexTool", "name": "a"}, {"type": "SearchIndexTool", "name": "b"}]),
    );
    let id = agent(&r, &json!([{"type": "AgentTool"}]));
    refused(
        &run(&r, &id, &json!({"agent_id": inner, "input": input})),
        429,
        "The agent run passed its limit of 1 tool calls",
    );
}

#[test]
fn a_run_reads_the_agent_and_lists_nothing() {
    let r = rig(1, AgentLimits::default(), false);
    let id = agent(&r, &json!([{"type": "ReadFromScratchPadTool"}]));
    let (gets, puts) = (
        r.store.meter().count(S3Op::Get),
        r.store.meter().count(S3Op::Put),
    );
    ok(&run(&r, &id, &json!({})));
    assert_eq!(
        r.store.meter().count(S3Op::Get) - gets,
        2,
        "the marker and the agent"
    );
    assert_eq!(r.store.meter().count(S3Op::Put), puts);
    assert_eq!(r.store.meter().count(S3Op::List), 0);
}
