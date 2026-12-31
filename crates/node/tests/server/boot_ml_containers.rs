//! docs/specs/ml-commons slice 5e: agentic memory on a booted node: containers, and the
//! working memories and sessions they hold, as documents of ordinary indexes.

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
        &format!("/_plugins/_ml/memory_containers{path}"),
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

fn refused(n: &Node, method: &str, path: &str, body: Option<&Value>, status: u16, reason: &str) {
    let (code, v, text) = call(n, method, path, body);
    assert_eq!(code, status, "{method} {path}: {text}");
    let got = v["error"]["reason"].as_str().unwrap_or_default();
    assert!(got.contains(reason), "{reason:?} not in {text}");
}

fn container(n: &Node) -> String {
    let body = json!({"name": "c", "description": "d", "configuration": {"index_prefix": "t1"}});
    ok(n, "POST", "/_create", Some(&body))["memory_container_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn a_container_is_created_read_updated_searched_and_deleted() {
    let dir = TempDir::new("ml-containers");
    let n = boot(&dir);
    let made = ok(
        &n,
        "POST",
        "/_create",
        Some(&json!({"name": "c", "description": "d", "configuration": {"index_prefix": "t1"}})),
    );
    assert_eq!(made["status"], "created");
    let id = made["memory_container_id"].as_str().unwrap().to_owned();
    let got = ok(&n, "GET", &format!("/{id}"), None);
    assert_eq!(got["name"], "c");
    assert_eq!(got["configuration"]["index_prefix"], "t1");
    assert_eq!(got["configuration"]["use_system_index"], true);
    assert!(got.get("owner").is_none());
    let put = ok(
        &n,
        "PUT",
        &format!("/{id}"),
        Some(&json!({"name": "renamed"})),
    );
    assert_eq!(put["result"], "updated");
    assert_eq!(ok(&n, "GET", &format!("/{id}"), None)["name"], "renamed");
    let found = ok(
        &n,
        "POST",
        "/_search",
        Some(&json!({"query": {"match_all": {}}})),
    );
    assert_eq!(
        found["hits"]["hits"].as_array().unwrap().len(),
        1,
        "{found}"
    );
    assert_eq!(found["hits"]["hits"][0]["_id"], id.as_str());
    let gone = ok(&n, "DELETE", &format!("/{id}"), None);
    assert_eq!(gone["result"], "deleted");
    refused(
        &n,
        "GET",
        &format!("/{id}"),
        None,
        404,
        "Failed to find memory container with the provided memory container id",
    );
    refused(
        &n,
        "DELETE",
        &format!("/{id}"),
        None,
        404,
        "Memory container not found",
    );
}

#[test]
fn a_working_memory_and_its_session_are_added_read_updated_searched_and_deleted() {
    let dir = TempDir::new("ml-containers-memory");
    let n = boot(&dir);
    let id = container(&n);
    let added = ok(
        &n,
        "POST",
        &format!("/{id}/memories"),
        Some(
            &json!({"messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}],
            "namespace": {"session_id": "s1", "user_id": "u"}, "tags": {"k": "v"}}),
        ),
    );
    assert_eq!(added["session_id"], "s1");
    let memory = added["working_memory_id"].as_str().unwrap().to_owned();
    let path = format!("/{id}/memories/working/{memory}");
    let got = ok(&n, "GET", &path, None);
    assert_eq!(got["payload_type"], "conversational");
    assert_eq!(got["namespace"]["user_id"], "u");
    assert_eq!(got["memory_container_id"], id.as_str());
    let session = ok(&n, "GET", &format!("/{id}/memories/sessions/s1"), None);
    assert_eq!(session["memory_container_id"], id.as_str());
    ok(
        &n,
        "POST",
        &format!("/{id}/memories"),
        Some(&json!({"namespace": {"session_id": "s1"}})),
    );
    let put = ok(&n, "PUT", &path, Some(&json!({"tags": {"k": "w"}})));
    assert_eq!(put["result"], "updated");
    assert_eq!(ok(&n, "GET", &path, None)["tags"]["k"], "w");
    let found = ok(
        &n,
        "POST",
        &format!("/{id}/memories/working/_search"),
        Some(&json!({"query": {"term": {"session_id": "s1"}}})),
    );
    assert_eq!(
        found["hits"]["hits"].as_array().unwrap().len(),
        2,
        "{found}"
    );
    assert_eq!(ok(&n, "DELETE", &path, None)["result"], "deleted");
    refused(&n, "GET", &path, None, 404, "Memory not found");
    refused(
        &n,
        "GET",
        &format!("/{id}/memories/long-term/x"),
        None,
        404,
        "Memory index not found",
    );
}

#[test]
fn what_stock_refuses_is_refused_with_its_text() {
    let dir = TempDir::new("ml-containers-refused");
    let n = boot(&dir);
    refused(
        &n,
        "POST",
        "/_create",
        Some(&json!({})),
        400,
        "name is null",
    );
    refused(
        &n,
        "POST",
        "/_create",
        Some(&json!({"name": "c", "configuration": {"index_prefix": "a b"}})),
        400,
        "missing or invalid index prefix [a b]",
    );
    refused(
        &n,
        "POST",
        "/_create",
        Some(&json!({"name": "c", "configuration": {"llm_id": "nope"}})),
        400,
        "LLM model with ID nope not found",
    );
    refused(
        &n,
        "POST",
        "/_search",
        None,
        400,
        "request body or source parameter is required",
    );
    let id = container(&n);
    refused(
        &n,
        "POST",
        &format!("/{id}/memories"),
        Some(&json!({"infer": true})),
        400,
        "infer=true requires llm_model_id to be configured in memory storage",
    );
    refused(
        &n,
        "POST",
        &format!("/{id}/memories"),
        None,
        500,
        "Add memory request has empty body",
    );
    refused(
        &n,
        "POST",
        "/nope/memories",
        Some(&json!({"tags": {}})),
        404,
        "Memory container not found",
    );
    refused(
        &n,
        "GET",
        &format!("/{id}/memories/odd/x"),
        None,
        400,
        "Invalid memory type: odd. Must be one of: sessions, working, long-term, history",
    );
    refused(
        &n,
        "PUT",
        &format!("/{id}/memories/working/x"),
        Some(&json!({})),
        400,
        "Text cannot be null or empty",
    );
    refused(
        &n,
        "PUT",
        &format!("/{id}"),
        Some(&json!({"configuration": {"retention_policy": {"duration": 1}}})),
        403,
        "Cannot set retention_policy",
    );
}
