//! docs/specs/ml-commons slice 5a: the agent registry, in the shapes the stock recording holds.

use crate::support;

use std::net::TcpListener;
use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_mem::MemoryBudget;
use oss_node::ml_route::{MlService, routes};
use oss_rest::{Router, Server};
use serde_json::{Value, json};

const BUF: usize = 1 << 16;
const BASE: &str = "/_plugins/_ml/agents";

struct Rig {
    server: Server,
    store: Arc<Emulator>,
}

fn rig() -> Rig {
    let store = Arc::new(Emulator::new(1 << 28, 5));
    let blobs = Arc::clone(&store) as Arc<dyn BlobStore>;
    let service = MlService::new(&blobs, "", BUF);
    let router = routes(Router::new(), &Arc::new(service)).expect("routes");
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let budget = MemoryBudget::new(&support::budget_config());
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    Rig { server, store }
}

fn call(r: &Rig, method: &str, target: &str, body: Option<&Value>) -> support::Reply {
    let bytes = body.map(Value::to_string);
    support::request(
        r.server.local_addr(),
        method,
        target,
        bytes.as_deref().map(str::as_bytes),
    )
}

fn json_of(reply: &support::Reply) -> Value {
    serde_json::from_str(&reply.text()).unwrap_or_else(|e| panic!("{e}: {}", reply.text()))
}

fn register(r: &Rig, body: &Value) -> support::Reply {
    call(r, "POST", &format!("{BASE}/_register"), Some(body))
}

fn id_of(reply: &support::Reply) -> String {
    assert_eq!(reply.status, 200, "{}", reply.text());
    json_of(reply)["agent_id"]
        .as_str()
        .expect("an id")
        .to_owned()
}

fn flow(name: &str) -> Value {
    json!({"name": name, "type": "flow", "description": "d",
           "tools": [{"type": "MLModelTool", "parameters": {"model_id": "nope"}}]})
}

#[test]
fn an_agent_registers_reads_searches_and_deletes_in_stocks_shapes() {
    let r = rig();
    let id = id_of(&register(&r, &flow("compat-a1")));
    let got = json_of(&call(&r, "GET", &format!("{BASE}/{id}"), None));
    assert_eq!(got["name"], "compat-a1");
    assert_eq!(got["type"], "flow");
    assert_eq!(got["description"], "d");
    assert_eq!(
        got["tools"],
        json!([{"type": "MLModelTool", "parameters": {"model_id": "nope"},
                "include_output_in_agent_response": false}])
    );
    assert_eq!(got["is_hidden"], false);
    assert!(got["created_time"].as_u64().is_some() && got["last_updated_time"].as_u64().is_some());

    let bare = id_of(&register(
        &r,
        &json!({"name": "compat-a2", "type": "flow", "description": "d"}),
    ));
    let search = json_of(&call(
        &r,
        "POST",
        &format!("{BASE}/_search"),
        Some(&json!({"query": {"match_all": {}}})),
    ));
    assert_eq!(
        search["hits"]["total"],
        json!({"value": 2, "relation": "eq"})
    );
    let hit = &search["hits"]["hits"][0];
    assert_eq!(hit["_index"], ".plugins-ml-agent");
    assert_eq!(hit["_source"]["is_hidden"], false);
    let by_get = call(&r, "GET", &format!("{BASE}/_search"), None);
    assert_eq!(by_get.status, 200, "{}", by_get.text());

    let gone = json_of(&call(&r, "DELETE", &format!("{BASE}/{id}"), None));
    assert_eq!(gone["result"], "deleted");
    assert_eq!(gone["_index"], ".plugins-ml-agent");
    assert_eq!(gone["forced_refresh"], true);
    let missing = call(&r, "GET", &format!("{BASE}/{id}"), None);
    assert_eq!(missing.status, 404);
    assert!(missing.text().contains(&format!(
        "Failed to find agent with the provided agent id: {id}"
    )));
    assert_eq!(
        call(&r, "DELETE", &format!("{BASE}/{id}"), None).status,
        404
    );
    assert!(
        call(&r, "DELETE", &format!("{BASE}/{id}"), None)
            .text()
            .contains("Fail to find ml agent")
    );
    assert_eq!(
        call(&r, "DELETE", &format!("{BASE}/{bare}"), None).status,
        200
    );
}

#[test]
fn a_definition_stock_refuses_is_refused_with_its_text_and_stores_nothing() {
    let r = rig();
    let put = r.store.meter().count(S3Op::Put);
    let reply = register(
        &r,
        &json!({"name": "compat-a3", "type": "nope", "description": "d", "tools": []}),
    );
    assert_eq!(reply.status, 400, "{}", reply.text());
    assert!(reply.text().contains("illegal_argument_exception"));
    assert!(reply.text().contains("Invalid Agent Type"));
    for (body, text) in [
        (json!({"type": "flow"}), "Agent name can't be null"),
        (
            json!({"name": "a", "type": "conversational"}),
            "We need model information",
        ),
        (
            json!({"name": "a", "type": "flow", "tools": [{"type": "T"}, {"type": "T"}]}),
            "Duplicate tool",
        ),
    ] {
        let reply = register(&r, &body);
        assert_eq!(reply.status, 400, "{}", reply.text());
        assert!(reply.text().contains(text), "{}", reply.text());
    }
    let planner = register(
        &r,
        &json!({"name": "p", "type": "plan_execute_and_reflect"}),
    );
    assert_eq!(planner.status, 500, "{}", planner.text());
    assert_eq!(r.store.meter().count(S3Op::Put), put, "nothing was written");
}

#[test]
fn a_planner_is_stored_with_the_conversational_agent_it_runs_its_steps_through() {
    let r = rig();
    let id = id_of(&register(
        &r,
        &json!({"name": "plan", "type": "plan_execute_and_reflect",
        "llm": {"model_id": "m"}, "parameters": {"k": "v"}}),
    ));
    let planner = json_of(&call(&r, "GET", &format!("{BASE}/{id}"), None));
    let executor_id = planner["parameters"]["executor_agent_id"]
        .as_str()
        .expect("linked");
    assert_eq!(planner["parameters"]["k"], "v");
    let executor = json_of(&call(&r, "GET", &format!("{BASE}/{executor_id}"), None));
    assert_eq!(executor["name"], "plan (ReAct)");
    assert_eq!(executor["type"], "CONVERSATIONAL");
    assert_eq!(executor["llm"]["model_id"], "m");
}

#[test]
fn an_update_merges_into_the_stored_agent_and_refuses_what_stock_refuses() {
    let r = rig();
    let id = id_of(&register(&r, &flow("before")));
    let reply = call(
        &r,
        "PUT",
        &format!("{BASE}/{id}"),
        Some(&json!({"name": "after", "parameters": {"p": 1}})),
    );
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(json_of(&reply)["result"], "updated");
    let got = json_of(&call(&r, "GET", &format!("{BASE}/{id}"), None));
    assert_eq!(got["name"], "after");
    assert_eq!(got["parameters"], json!({"p": "1"}));
    assert_eq!(
        got["description"], "d",
        "what the body did not name is kept"
    );
    let reply = call(
        &r,
        "PUT",
        &format!("{BASE}/{id}"),
        Some(&json!({"type": "conversational"})),
    );
    assert_eq!(reply.status, 400);
    assert!(reply.text().contains("Agent type cannot be updated"));
    let reply = call(
        &r,
        "PUT",
        &format!("{BASE}/nope"),
        Some(&json!({"name": "x"})),
    );
    assert_eq!(reply.status, 404);
    assert!(reply.text().contains("Failed to get agent with ID nope"));
}

#[test]
fn registering_costs_what_a_put_costs_and_nothing_lists() {
    let r = rig();
    let gets = r.store.meter().count(S3Op::Get);
    let puts = r.store.meter().count(S3Op::Put);
    id_of(&register(&r, &flow("cost")));
    assert_eq!(r.store.meter().count(S3Op::Get) - gets, 1, "the marker");
    assert_eq!(
        r.store.meter().count(S3Op::Put) - puts,
        2,
        "the document and the marker"
    );
    assert_eq!(r.store.meter().count(S3Op::List), 0);
}
