//! docs/specs/ml-commons slice 5c: conversational memory on a booted node: memories and their
//! messages are documents of two ordinary indexes, written and read through the node's own
//! bulk and search.

use crate::support;

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;
use serde_json::{Value, json};

fn boot(dir: &TempDir) -> Node {
    let root = dir.path().display().to_string();
    let lookup = |key: &str| match key {
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some(crate::spare_addr().to_owned()),
        _ => None,
    };
    start(&NodeConfig::from_lookup(lookup).expect("valid")).expect("starts")
}

fn call(n: &Node, method: &str, path: &str, body: Option<&Value>) -> (u16, Value, String) {
    let bytes = body.map(Value::to_string);
    let r = support::request(
        n.addr(),
        method,
        &format!("/_plugins/_ml/{path}"),
        bytes.as_deref().map(str::as_bytes),
    );
    let text = r.text();
    (
        r.status,
        serde_json::from_str(&text).unwrap_or(Value::Null),
        text,
    )
}

fn ok(n: &Node, method: &str, path: &str, body: Option<&Value>) -> Value {
    let (status, v, text) = call(n, method, path, body);
    assert_eq!(status, 200, "{method} {path}: {text}");
    v
}

fn memory(n: &Node, name: &str) -> String {
    ok(n, "POST", "memory", Some(&json!({"name": name})))["memory_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn say(n: &Node, memory: &str, body: &Value) -> String {
    ok(n, "POST", &format!("memory/{memory}/messages"), Some(body))["message_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn a_memory_is_created_read_listed_updated_and_deleted_in_stocks_shapes() {
    let dir = TempDir::new("ml-memory");
    let n = boot(&dir);
    let created = call(&n, "POST", "memory", Some(&json!({"name": "compat-mem"})));
    assert_eq!(created.0, 200, "{}", created.2);
    let id = created.1["memory_id"].as_str().unwrap().to_owned();
    assert_eq!(created.1.as_object().unwrap().len(), 1);
    let got = call(&n, "GET", &format!("memory/{id}"), None);
    assert_eq!(got.0, 200, "{}", got.2);
    assert_eq!(got.1["memory_id"], id.as_str());
    assert!(got.1["create_time"].is_string());
    assert_eq!(got.1.as_object().unwrap().len(), 4, "{}", got.2);
    assert_eq!(got.1["name"], "compat-mem");
    assert!(got.1["updated_time"].is_string());
    assert!(got.1.get("additional_info").is_none());
    let put = ok(
        &n,
        "PUT",
        &format!("memory/{id}"),
        Some(&json!({"name": "renamed", "additional_info": {"k": "v"}})),
    );
    assert_eq!(put["result"], "updated");
    assert_eq!(put["_index"], ".plugins-ml-memory-meta");
    let again = ok(&n, "GET", &format!("memory/{id}"), None);
    assert_eq!(again["name"], "renamed");
    assert_eq!(again["additional_info"], json!({"k": "v"}));
    let other = memory(&n, "second");
    let list = ok(&n, "GET", "memory", None);
    let names: Vec<&str> = list["memories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["second", "renamed"], "newest first: {list}");
    assert!(list.get("next_token").is_none());
    let page = ok(&n, "GET", "memory?max_results=1", None);
    assert_eq!(page["memories"].as_array().unwrap().len(), 1);
    assert_eq!(page["next_token"], 1);
    let next = ok(&n, "GET", "memory?max_results=1&next_token=1", None);
    assert_eq!(next["memories"][0]["memory_id"], id.as_str());
    assert_eq!(
        ok(&n, "DELETE", &format!("memory/{other}"), None),
        json!({"success": true})
    );
    let gone = call(&n, "GET", &format!("memory/{other}"), None);
    assert_eq!(gone.0, 404, "{}", gone.2);
    assert_eq!(
        gone.1["error"]["reason"],
        format!("Memory [{other}] not found")
    );
}

#[test]
fn messages_are_added_listed_in_order_read_and_updated() {
    let dir = TempDir::new("ml-memory-messages");
    let n = boot(&dir);
    let m = memory(&n, "chat");
    let first = say(
        &n,
        &m,
        &json!({"input": "hi", "response": "hello", "origin": "o"}),
    );
    std::thread::sleep(std::time::Duration::from_millis(5));
    let second = say(
        &n,
        &m,
        &json!({"input": "bye", "additional_info": {"k": "v"}}),
    );
    let list = ok(&n, "GET", &format!("memory/{m}/messages"), None);
    let inputs: Vec<&str> = list["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["input"].as_str().unwrap())
        .collect();
    assert_eq!(inputs, ["hi", "bye"], "{list}");
    assert!(list["messages"][0].get("trace_number").is_none());
    let one = ok(&n, "GET", &format!("memory/message/{first}"), None);
    assert_eq!(one["response"], "hello");
    assert_eq!(one["memory_id"], m.as_str());
    assert_eq!(one["message_id"], first.as_str());
    let put = ok(
        &n,
        "PUT",
        &format!("memory/message/{second}"),
        Some(&json!({"response": "later", "additional_info": {"j": "w"}})),
    );
    assert_eq!(put["_index"], ".plugins-ml-memory-message");
    let two = ok(&n, "GET", &format!("memory/message/{second}"), None);
    assert_eq!(two["response"], "later");
    assert_eq!(two["additional_info"], json!({"k": "v", "j": "w"}));
    assert_eq!(two["input"], "bye");
    let paged = ok(
        &n,
        "GET",
        &format!("memory/{m}/messages?max_results=1"),
        None,
    );
    assert_eq!(paged["next_token"], 1);
    let meta = ok(&n, "GET", &format!("memory/{m}"), None);
    assert!(meta["updated_time"].as_str().unwrap() >= meta["create_time"].as_str().unwrap());
}

#[test]
fn traces_belong_to_their_message_and_come_in_step_order() {
    let dir = TempDir::new("ml-memory-traces");
    let n = boot(&dir);
    let m = memory(&n, "chat");
    let turn = say(&n, &m, &json!({"input": "q"}));
    for step in [2, 1, 3] {
        say(
            &n,
            &m,
            &json!({"input": format!("step {step}"), "trace_number": step, "parent_message_id": turn}),
        );
    }
    let other = say(&n, &m, &json!({"input": "q2"}));
    let traces = ok(&n, "GET", &format!("memory/message/{turn}/traces"), None);
    let steps: Vec<&str> = traces["traces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["input"].as_str().unwrap())
        .collect();
    assert_eq!(steps, ["step 1", "step 2", "step 3"], "{traces}");
    assert_eq!(traces["traces"][0]["parent_message_id"], turn.as_str());
    assert_eq!(traces["traces"][0]["trace_number"], 1);
    let none = ok(&n, "GET", &format!("memory/message/{other}/traces"), None);
    assert_eq!(none["traces"], json!([]));
    let turns = ok(&n, "GET", &format!("memory/{m}/messages"), None);
    assert_eq!(
        turns["messages"].as_array().unwrap().len(),
        2,
        "traces are not turns: {turns}"
    );
}

#[test]
fn a_memory_and_its_messages_are_searched_and_deleted_together() {
    let dir = TempDir::new("ml-memory-search");
    let n = boot(&dir);
    let a = memory(&n, "a");
    let b = memory(&n, "b");
    let in_a = say(&n, &a, &json!({"input": "apples are red"}));
    say(&n, &a, &json!({"input": "pears are green"}));
    say(&n, &b, &json!({"input": "apples elsewhere"}));
    let hits = ok(
        &n,
        "POST",
        &format!("memory/{a}/_search"),
        Some(&json!({"query": {"match": {"input": "apples"}}})),
    );
    assert_eq!(hits["hits"]["hits"].as_array().unwrap().len(), 1, "{hits}");
    assert_eq!(hits["hits"]["hits"][0]["_id"], in_a.as_str());
    let all = ok(&n, "POST", &format!("memory/{a}/_search"), Some(&json!({})));
    assert_eq!(all["hits"]["hits"].as_array().unwrap().len(), 2, "{all}");
    let memories = ok(
        &n,
        "POST",
        "memory/_search",
        Some(&json!({"query": {"match_all": {}}})),
    );
    assert_eq!(memories["hits"]["hits"].as_array().unwrap().len(), 2);
    assert_eq!(
        ok(&n, "DELETE", &format!("memory/{a}"), None),
        json!({"success": true})
    );
    assert_eq!(
        call(&n, "GET", &format!("memory/message/{in_a}"), None).0,
        404
    );
    let left = ok(&n, "POST", &format!("memory/{b}/_search"), Some(&json!({})));
    assert_eq!(left["hits"]["hits"].as_array().unwrap().len(), 1, "{left}");
}

#[test]
fn what_stock_refuses_is_refused_with_its_text() {
    let dir = TempDir::new("ml-memory-refusals");
    let n = boot(&dir);
    let m = memory(&n, "chat");
    let refused = |r: (u16, Value, String), status: u16, reason: &str| {
        assert_eq!(r.0, status, "{}", r.2);
        assert_eq!(r.1["error"]["reason"], reason, "{}", r.2);
    };
    refused(
        call(
            &n,
            "POST",
            &format!("memory/{m}/messages"),
            Some(&json!({"input": ""})),
        ),
        400,
        "At least one of the following parameters must be non-empty: input, prompt_template, response, origin, additional_info",
    );
    refused(
        call(&n, "POST", &format!("memory/{m}/messages"), None),
        400,
        "request body is required",
    );
    refused(
        call(
            &n,
            "POST",
            "memory/nope/messages",
            Some(&json!({"input": "x"})),
        ),
        404,
        "Memory [nope] not found",
    );
    refused(
        call(&n, "GET", "memory/message/nope", None),
        404,
        "Message [nope] not found",
    );
    refused(
        call(&n, "GET", "memory/message/nope/traces", None),
        404,
        "Message [nope] not found",
    );
    refused(
        call(
            &n,
            "PUT",
            "memory/message/nope",
            Some(&json!({"response": "r"})),
        ),
        404,
        "message [nope] not found",
    );
    refused(
        call(&n, "PUT", &format!("memory/{m}"), None),
        400,
        "Failed to update conversation: Request body is empty",
    );
    refused(
        call(&n, "GET", "memory?max_results=0", None),
        400,
        "Can't list 0 or negative conversations",
    );
    refused(
        call(
            &n,
            "GET",
            &format!("memory/{m}/messages?max_results=-1"),
            None,
        ),
        400,
        "The number of interactions to retrieve must be positive",
    );
    refused(
        call(
            &n,
            "GET",
            &format!("memory/{m}/messages?next_token=-1"),
            None,
        ),
        400,
        "The starting position must be nonnegative",
    );
    refused(
        call(&n, "POST", "memory", Some(&json!({"additional_info": "x"}))),
        400,
        "class java.lang.String cannot be cast to class java.util.Map (java.lang.String and java.util.Map are in module java.base of loader 'bootstrap')",
    );
}

#[test]
fn a_conversational_flow_with_memory_records_the_turn_it_answers() {
    let dir = TempDir::new("ml-memory-agent");
    let n = boot(&dir);
    let m = memory(&n, "chat");
    let agent = ok(
        &n,
        "POST",
        "agents/_register",
        Some(&json!({"name": "talk", "type": "conversational_flow", "description": "d",
            "memory": {"type": "conversation_index"},
            "tools": [{"type": "WriteToScratchPadTool", "name": "w", "parameters": {"notes": "x"}}]})),
    )["agent_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let ran = ok(
        &n,
        "POST",
        &format!("agents/{agent}/_execute"),
        Some(&json!({"parameters": {"question": "why?", "memory_id": m}})),
    );
    assert_eq!(
        ran["inference_results"][0]["output"][0]["result"],
        "Wrote to scratchpad: x"
    );
    let turns = ok(&n, "GET", &format!("memory/{m}/messages"), None);
    assert_eq!(turns["messages"].as_array().unwrap().len(), 1, "{turns}");
    assert_eq!(turns["messages"][0]["input"], "why?");
    assert_eq!(
        turns["messages"][0]["additional_info"],
        json!({"w.output": "Wrote to scratchpad: x"})
    );
    let no_question = call(
        &n,
        "POST",
        &format!("agents/{agent}/_execute"),
        Some(&json!({"parameters": {"memory_id": m}})),
    );
    assert_eq!(no_question.0, 400, "{}", no_question.2);
    let no_memory = call(
        &n,
        "POST",
        &format!("agents/{agent}/_execute"),
        Some(&json!({"parameters": {"question": "q", "memory_id": "nope"}})),
    );
    assert_eq!(no_memory.0, 404, "{}", no_memory.2);
    let without = ok(
        &n,
        "POST",
        &format!("agents/{agent}/_execute"),
        Some(&json!({"parameters": {"question": "q"}})),
    );
    assert!(
        without["inference_results"].is_array(),
        "no memory_id means nothing recorded"
    );
    assert_eq!(
        ok(&n, "GET", &format!("memory/{m}/messages"), None)["messages"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}
