//! docs/specs/index-migration AC-14 through a booted node's routes: a run
//! that failed for a reason another try may not meet is resumed on its own
//! once its wait passes, at most `serverless.migration.max_attempts` times;
//! a cancel ends a run waiting to be resumed at once, and none is resumed
//! when the setting is 0.

use std::time::{Duration, Instant};

use oss_node::boot::Node;
use oss_testkit::TempDir;

use super::{alias_members, boot, call, count, indices, json, wait_for};

fn settings(node: &Node, body: &str) {
    let r = call(node, "PUT", "/_cluster/settings", Some(body));
    assert_eq!(r.status, 200, "{}", r.text());
}

/// The record of `id` once `done` holds for it, within 60 s.
fn wait_until(
    node: &Node,
    id: &str,
    done: impl Fn(&serde_json::Value) -> bool,
) -> serde_json::Value {
    let started = Instant::now();
    loop {
        let r = call(node, "GET", &format!("/_serverless/migrations/{id}"), None);
        assert_eq!(r.status, 200, "{}", r.text());
        let record = json(&r);
        if done(&record) {
            return record;
        }
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "still {record}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The registry's count of entries in `state`, over a whole walk.
fn listed(node: &Node, state: &str) -> u64 {
    let mut total = 0u64;
    let mut cursor = String::new();
    loop {
        let target = if cursor.is_empty() {
            "/_serverless/migrations".to_owned()
        } else {
            format!("/_serverless/migrations?cursor={cursor}")
        };
        let r = call(node, "GET", &target, None);
        assert_eq!(r.status, 200, "{}", r.text());
        let page = json(&r);
        total = page["counts"][state]
            .as_u64()
            .map_or(total, |n| total.saturating_add(n));
        match page["next_cursor"].as_str() {
            Some(next) => next.clone_into(&mut cursor),
            None => return total,
        }
    }
}

fn waiting(record: &serde_json::Value) -> bool {
    record["phase"] == "failed" && record["retry_at_millis"].is_u64()
}

/// A copy that writes its target one document a bulk, so the node's log
/// passes 64 blobs before the copy ends: a failure that may pass.
const SHORT_PIN: &str = r#"{"persistent":{"serverless.migration.max_pinned_blobs":64,"serverless.migration.bulk_docs":1}}"#;

/// What [`SHORT_PIN`] set, back at its default.
const LONG_PIN: &str = r#"{"persistent":{"serverless.migration.max_pinned_blobs":null,"serverless.migration.bulk_docs":null}}"#;

/// `src` and `dst` as [`indices`] makes them, and 120 documents more in
/// `src`, tenant c.
fn loaded(node: &Node) {
    indices(node);
    let mut bulk = String::new();
    for n in 30..150 {
        bulk.push_str(&format!(
            "{{\"index\":{{\"_index\":\"src\",\"_id\":\"d{n}\"}}}}\n{{\"tenant\":\"c\",\"body\":\"x\"}}\n"
        ));
    }
    let r = call(node, "POST", "/_bulk?refresh=true", Some(&bulk));
    assert_eq!(json(&r)["errors"], false, "{}", r.text());
}

#[test]
fn a_run_that_failed_for_a_passing_reason_is_resumed_on_its_own() {
    let dir = TempDir::new("migration-retry");
    let node = boot(dir.path());
    loaded(&node);
    settings(
        &node,
        r#"{"persistent":{"serverless.migration.retry_millis":2000,"serverless.migration.max_attempts":3}}"#,
    );
    settings(&node, SHORT_PIN);
    let r = call(
        &node,
        "POST",
        "/_serverless/migrations/r",
        Some(r#"{"source":"src","target":"dst"}"#),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let failed = wait_until(&node, "r", waiting);
    assert!(
        failed["reason"]
            .as_str()
            .is_some_and(|w| w.contains("serverless.migration.max_pinned_blobs")),
        "{failed}"
    );
    assert!(failed.get("attempts").is_none(), "{failed}");
    // Still active in the registry while it waits.
    assert_eq!(listed(&node, "active"), 1);
    settings(&node, LONG_PIN);
    let done = wait_until(&node, "r", |r| r["phase"] == "cut_over");
    assert_eq!(done["attempts"], 1, "{done}");
    assert!(done.get("retry_at_millis").is_none(), "{done}");
    assert_eq!(alias_members(&node), ["dst"]);
    assert_eq!(count(&node, "dst", "{}"), 150, "{done}");
}

#[test]
fn a_run_is_resumed_at_most_max_attempts_times() {
    let dir = TempDir::new("migration-retry-cap");
    let node = boot(dir.path());
    loaded(&node);
    settings(
        &node,
        r#"{"persistent":{"serverless.migration.retry_millis":100,"serverless.migration.max_attempts":2}}"#,
    );
    settings(&node, SHORT_PIN);
    let body = r#"{"source":"src","target":"dst"}"#;
    let r = call(&node, "POST", "/_serverless/migrations/r", Some(body));
    assert_eq!(r.status, 200, "{}", r.text());
    let last = wait_until(&node, "r", |r| r["phase"] == "failed" && !waiting(r));
    assert_eq!(last["attempts"], 2, "{last}");
    // A resume asked for starts the count again.
    settings(&node, LONG_PIN);
    let r = call(&node, "POST", "/_serverless/migrations/r/_resume", None);
    assert_eq!(r.status, 200, "{}", r.text());
    let done = wait_for(&node, "r", "cut_over");
    assert!(done.get("attempts").is_none(), "{done}");
}

#[test]
fn a_cancel_ends_a_run_waiting_to_be_resumed() {
    let dir = TempDir::new("migration-retry-cancel");
    let node = boot(dir.path());
    loaded(&node);
    settings(
        &node,
        r#"{"persistent":{"serverless.migration.retry_millis":600000}}"#,
    );
    settings(&node, SHORT_PIN);
    let body = r#"{"source":"src","target":"dst"}"#;
    let r = call(&node, "POST", "/_serverless/migrations/r", Some(body));
    assert_eq!(r.status, 200, "{}", r.text());
    wait_until(&node, "r", waiting);
    let c = call(&node, "POST", "/_serverless/migrations/r/_cancel", None);
    assert_eq!(c.status, 200, "{}", c.text());
    let ended = wait_until(&node, "r", |r| r["phase"] == "cancelled");
    assert!(ended.get("retry_at_millis").is_none(), "{ended}");
    let again = call(&node, "POST", "/_serverless/migrations/r/_cancel", None);
    assert_eq!(again.status, 409, "{}", again.text());
    assert_eq!(listed(&node, "final"), 1);
}

#[test]
fn no_run_is_resumed_on_its_own_at_zero_attempts() {
    let dir = TempDir::new("migration-retry-off");
    let node = boot(dir.path());
    loaded(&node);
    settings(
        &node,
        r#"{"persistent":{"serverless.migration.max_attempts":0}}"#,
    );
    settings(&node, SHORT_PIN);
    let body = r#"{"source":"src","target":"dst"}"#;
    let r = call(&node, "POST", "/_serverless/migrations/r", Some(body));
    assert_eq!(r.status, 200, "{}", r.text());
    let failed = wait_until(&node, "r", |r| r["phase"] == "failed");
    assert!(failed.get("retry_at_millis").is_none(), "{failed}");
    assert!(failed.get("attempts").is_none(), "{failed}");
}
