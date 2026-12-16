//! docs/specs/search-profile: every route that reads a search body either
//! answers a requested profile or refuses it.

use crate::support::{Node, request, start};

fn post(node: &Node, path: &str, body: &str) -> (u16, serde_json::Value) {
    let r = request(node.addr(), "POST", path, Some(body.as_bytes()));
    let text = r.text();
    (
        r.status,
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}")),
    )
}

fn profiled(v: &serde_json::Value) {
    assert_eq!(v["profile"]["shards"], serde_json::json!([]), "{v}");
    assert!(
        v["profile"]["serverless"]["took_in_nanos"]
            .as_u64()
            .is_some(),
        "{v}"
    );
    assert!(
        v["profile"]["serverless"]["store"]["get"]
            .as_u64()
            .is_some(),
        "{v}"
    );
}

const ASK: &str = r#"{"profile":true,"query":{"match_all":{}}}"#;

#[test]
fn a_search_over_several_indices_and_an_aggregation_answer_a_profile() {
    let node = start();
    let (status, v) = post(&node, "/compat-term,compat-bool/_search", ASK);
    assert_eq!(status, 200, "{v}");
    profiled(&v);
    let (status, v) = post(
        &node,
        "/compat-term/_search",
        r#"{"profile":true,"size":0,"aggs":{"t":{"terms":{"field":"year"}}}}"#,
    );
    assert_eq!(status, 200, "{v}");
    profiled(&v);
    assert!(v["aggregations"]["t"]["buckets"].is_array(), "{v}");
}

#[test]
fn a_route_that_writes_no_profile_refuses_one() {
    let node = start();
    for (path, body) in [
        ("/compat-term/_search?scroll=1m", ASK),
        (
            "/compat-term/_search/template",
            r#"{"source":"{\"profile\":true,\"query\":{\"match_all\":{}}}"}"#,
        ),
        ("/compat-term/_count", ASK),
    ] {
        let r = request(node.addr(), "POST", path, Some(body.as_bytes()));
        assert_eq!(r.status, 400, "{path}: {}", r.text());
    }
}
