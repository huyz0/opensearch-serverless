//! docs/specs/query-insights: a search is recorded and
//! `GET /_insights/top_queries` answers it with where its time went.

use crate::support::{request, request_with, start};

fn top(node: &crate::support::Node, query: &str) -> (u16, serde_json::Value) {
    let r = request(
        node.addr(),
        "GET",
        &format!("/_insights/top_queries{query}"),
        None,
    );
    let text = r.text();
    (
        r.status,
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}")),
    )
}

#[test]
fn a_search_is_recorded_with_its_breakdown_and_filters_narrow_the_answer() {
    let node = start();
    let body = br#"{"query":{"match_all":{}},"size":1}"#;
    for id in ["nightly-report", "dashboard"] {
        let r = request_with(
            node.addr(),
            "POST",
            "/compat-term/_search",
            Some(body),
            None,
            &[("X-Opaque-Id", id)],
        );
        assert_eq!(r.status, 200, "{}", r.text());
    }
    let (status, v) = top(&node, "");
    assert_eq!(status, 200, "{v}");
    let all = v["top_queries"].as_array().expect("a list");
    assert_eq!(all.len(), 2, "{v}");
    let first = &all[0];
    assert_eq!(first["indices"], serde_json::json!(["compat-term"]), "{v}");
    assert!(
        first["source"].as_str().unwrap().contains("match_all"),
        "{v}"
    );
    let s = &first["x_serverless"];
    let took = s["took_in_nanos"].as_u64().expect("took");
    let parts = s["coordinate_in_nanos"].as_u64().unwrap()
        + s["shard_wait_in_nanos"].as_u64().unwrap()
        + s["reduce_in_nanos"].as_u64().unwrap();
    assert!(took > 0 && parts <= took.saturating_add(1), "{v}");
    assert_eq!(s["status"], 200, "{v}");
    assert!(first["labels"]["X-Opaque-Id"].is_string(), "{v}");

    let (_, v) = top(&node, "?opaque_id=dashboard");
    let some = v["top_queries"].as_array().unwrap();
    assert_eq!(some.len(), 1, "{v}");
    assert_eq!(some[0]["labels"]["X-Opaque-Id"], "dashboard", "{v}");

    let (_, v) = top(&node, "?type=bytes&size=1");
    assert_eq!(v["top_queries"].as_array().unwrap().len(), 1, "{v}");
}

#[test]
fn a_type_that_is_not_kept_is_refused_and_the_route_never_records_itself() {
    let node = start();
    let (status, v) = top(&node, "?type=cpu");
    assert_eq!(status, 400, "{v}");
    let (status, v) = top(&node, "?size=0");
    assert_eq!(status, 400, "{v}");
    let (_, v) = top(&node, "");
    assert_eq!(v["top_queries"], serde_json::json!([]), "{v}");
}
