//! docs/specs/alerting-comments AC-7: the comment routes replayed against the
//! stock 3.10.0 recording (`fixtures/stock-plugins/alerting-comments.json`).

use std::sync::Arc;

use oss_node::ad_route::WindowSearch;
use oss_rest::RestError;
use serde_json::{Value, json};

use crate::alerting_routes::rig_with;
use crate::alerting_stock::replay;

/// The one-document source index of the recording.
struct OneDoc;

impl WindowSearch for OneDoc {
    fn search(&self, _indices: &[String], _body: &Value) -> Result<Value, RestError> {
        Ok(json!({
            "took": 1, "timed_out": false,
            "_shards": {"total": 1, "successful": 1, "skipped": 0, "failed": 0},
            "hits": {"total": {"value": 1, "relation": "eq"}, "max_score": null, "hits": []},
        }))
    }
}

/// Every step is replayed.
fn all(_: usize) -> bool {
    true
}

// AC-7
#[test]
fn the_stock_comment_recording_replays_without_a_difference() {
    let found = replay(
        "alerting-comments.json",
        all,
        rig_with(Arc::new(OneDoc)),
        &["compat-cm-src"],
    );
    assert!(found.is_empty(), "{}", found.join("\n"));
}

const COMMENTS: &str = "/_plugins/_alerting/comments";

/// Holds the process-wide Painless switch on for a test that runs a trigger.
fn painless() -> std::sync::MutexGuard<'static, ()> {
    let guard = crate::support::PAINLESS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    oss_reader::painless_switch::set_native_compile(true);
    guard
}

fn open_alert(r: &crate::alerting_routes::Rig) -> (String, String) {
    use crate::alerting_routes::{BASE, call, monitor};
    let mut body = monitor("commented", false);
    body["triggers"][0]["query_level_trigger"]["condition"]["script"]["source"] = json!("true");
    let (status, made) = call(r, "POST", BASE, Some(&body));
    assert_eq!(status, 201, "{made}");
    let id = made["_id"].as_str().expect("an id").to_owned();
    let (status, ran) = call(r, "POST", &format!("{BASE}/{id}/_execute"), None);
    assert_eq!(status, 200, "{ran}");
    let (_, listed) = call(r, "GET", &format!("{BASE}/alerts?monitorId={id}"), None);
    let alert = listed["alerts"][0]["id"].as_str().expect("an alert id");
    (id.clone(), alert.to_owned())
}

// AC-5
#[test]
fn a_comment_survives_an_acknowledge_of_its_alert() {
    use crate::alerting_routes::{BASE, call};
    let _switch = painless();
    let r = rig_with(Arc::new(OneDoc));
    let (id, alert) = open_alert(&r);
    assert!(alert.starts_with(&format!("{id}.")), "{alert}");
    let (status, made) = call(
        &r,
        "POST",
        &format!("{COMMENTS}/{alert}"),
        Some(&json!({"content": "look"})),
    );
    assert_eq!(status, 201, "{made}");
    let (status, acked) = call(
        &r,
        "POST",
        &format!("{BASE}/{id}/_acknowledge/alerts"),
        Some(&json!({"alerts": [alert]})),
    );
    assert_eq!(status, 200, "{acked}");
    let (status, found) = call(
        &r,
        "POST",
        &format!("{COMMENTS}/_search"),
        Some(&json!({"query": {"term": {"entity_id": alert}}})),
    );
    assert_eq!(status, 200, "{found}");
    assert_eq!(found["hits"]["total"]["value"], 1, "{found}");
    assert_eq!(found["hits"]["hits"][0]["_source"]["content"], "look");
}

// AC-6
#[test]
fn a_set_holds_at_most_two_hundred_comments_of_four_kib() {
    use crate::alerting_routes::call;
    let _switch = painless();
    let r = rig_with(Arc::new(OneDoc));
    let (_, alert) = open_alert(&r);
    let path = format!("{COMMENTS}/{alert}");
    let (status, big) = call(
        &r,
        "POST",
        &path,
        Some(&json!({"content": "x".repeat(4097)})),
    );
    assert_eq!(status, 400, "{big}");
    let (status, edge) = call(
        &r,
        "POST",
        &path,
        Some(&json!({"content": "x".repeat(4096)})),
    );
    assert_eq!(status, 201, "{edge}");
    for _ in 1..200 {
        let (status, made) = call(&r, "POST", &path, Some(&json!({"content": "c"})));
        assert_eq!(status, 201, "{made}");
    }
    let (status, over) = call(&r, "POST", &path, Some(&json!({"content": "c"})));
    assert_eq!(status, 429, "{over}");
}

// AC-6
#[test]
fn comment_bytes_stop_at_their_budget_and_leave_the_alerts_writable() {
    use crate::alerting_routes::{BASE, call};
    let _switch = painless();
    let r = rig_with(Arc::new(OneDoc));
    let (id, alert) = open_alert(&r);
    let path = format!("{COMMENTS}/{alert}");
    // Quotes serialize to two bytes each: the budget counts the stored form.
    let heavy = json!({"content": "\"".repeat(4096)});
    let mut stored = 0;
    loop {
        let (status, made) = call(&r, "POST", &path, Some(&heavy));
        if status == 429 {
            break;
        }
        assert_eq!(status, 201, "{made}");
        stored += 1;
        assert!(stored < 200, "the budget never stopped the comments");
    }
    assert!((10..=16).contains(&stored), "{stored}");
    let (status, ran) = call(&r, "POST", &format!("{BASE}/{id}/_execute"), None);
    assert_eq!(status, 200, "{ran}");
    let (status, acked) = call(
        &r,
        "POST",
        &format!("{BASE}/{id}/_acknowledge/alerts"),
        Some(&json!({"alerts": [alert]})),
    );
    assert_eq!(status, 200, "{acked}");
    assert_eq!(acked["success"], json!([alert]), "{acked}");
}

// AC-4
#[test]
fn a_search_naming_more_than_a_thousand_alerts_is_refused() {
    use crate::alerting_routes::call;
    let r = rig_with(Arc::new(OneDoc));
    let ids: Vec<String> = (0..1001).map(|i| format!("m{i}.a")).collect();
    let (status, answer) = call(
        &r,
        "POST",
        &format!("{COMMENTS}/_search"),
        Some(&json!({"query": {"terms": {"entity_id": ids}}})),
    );
    assert_eq!(status, 400, "{answer}");
    let (status, ok) = call(
        &r,
        "POST",
        &format!("{COMMENTS}/_search"),
        Some(&json!({"query": {"term": {"entity_id": "a b.c"}}})),
    );
    assert_eq!(status, 200, "{ok}");
    assert_eq!(ok["hits"]["total"]["value"], 0);
}
