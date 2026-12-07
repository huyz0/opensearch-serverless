use serde_json::{Value, json};

use crate::by_query_rig::{QUERY, Rig, call, requests, rig};
use crate::tasks_route::{hold_hits, reindex, task_id};

fn cancel(rig: &Rig, selector: &str) -> (u16, Value) {
    let response = call(rig, "POST", &format!("/_tasks/_cancel{selector}"), None);
    let body = serde_json::from_str(&response.text()).expect("cancellation JSON");
    (response.status, body)
}

#[test]
fn the_bulk_cancel_returns_stock_empty_groups_and_validates_selectors() {
    let rig = rig();
    let before = requests(&rig);
    for (query, expected) in [
        ("", json!({"nodes": {}})),
        ("?group_by=none", json!({"tasks": []})),
        ("?group_by=parents", json!({"tasks": {}})),
        ("?nodes=missing", json!({"nodes": {}})),
        ("?nodes=_local", json!({"nodes": {}})),
        ("?wait_for_completion=", json!({"nodes": {}})),
        ("?nodes=,", json!({"nodes": {}})),
        ("?parent_task_id=absent:123", json!({"nodes": {}})),
        ("?task_id=absent:-1", json!({"nodes": {}})),
    ] {
        assert_eq!(cancel(&rig, query), (200, expected), "{query}");
    }
    for (query, reason) in [
        ("?task_id=broken", "malformed task id broken"),
        ("?parent_task_id=broken", "malformed task id broken"),
        (
            "?group_by=bad",
            "[group_by] must be one of [nodes], [parents] or [none] but was [bad]",
        ),
        (
            "?wait_for_completion=bad",
            "Failed to parse value [bad] as only [true] or [false] are allowed.",
        ),
        (
            "?timeout=1s",
            "request [/_tasks/_cancel] contains unrecognized parameter: [timeout]",
        ),
    ] {
        let (status, body) = cancel(&rig, query);
        assert_eq!(status, 400, "{query}: {body}");
        assert_eq!(body["error"]["reason"], reason, "{query}: {body}");
    }
    let (status, body) = cancel(&rig, "?task_id=absent:42");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["nodes"], json!({}), "{body}");
    assert_eq!(
        body["node_failures"][0]["caused_by"]["type"],
        "no_such_node_exception"
    );
    assert_eq!(body["node_failures"][0]["node_id"], "absent");
    assert_eq!(requests(&rig), before);
}

#[test]
fn bulk_cancel_matches_action_patterns_and_retains_returned_tasks() {
    let rig = rig();
    hold_hits(&rig);
    rig.matches.close();
    let delete = task_id(&call(
        &rig,
        "POST",
        "/docs/_delete_by_query?wait_for_completion=false",
        Some(QUERY),
    ));
    let copy = task_id(&call(
        &rig,
        "POST",
        "/_reindex?wait_for_completion=false",
        Some(&reindex("")),
    ));
    let invalid_id = cancel(&rig, &format!("?task_id={delete}&nodes=unrelated"));
    let invalid_roles = cancel(&rig, "?nodes=_all,data:maybe");
    let invalid_blank = cancel(&rig, "?nodes=_all,data:%C2%A0");
    let running = call(&rig, "GET", &format!("/_tasks/{delete}"), None);
    let actions = "?nodes=node-*,missing&actions=indices:*/delete/byquery&group_by=parents";
    let (status, body) = cancel(&rig, actions);
    let (specific_status, specific) = cancel(&rig, &format!("?task_id={copy}&group_by=none"));
    rig.matches.open();
    assert_eq!(invalid_id.0, 400, "{invalid_id:?}");
    assert_eq!(
        invalid_id.1["error"]["type"],
        "action_request_validation_exception"
    );
    assert_eq!(invalid_roles.0, 400, "{invalid_roles:?}");
    assert_eq!(invalid_blank.0, 400, "{invalid_blank:?}");
    assert_eq!(
        invalid_roles.1["error"]["reason"],
        "Failed to parse value [maybe] as only [true] or [false] are allowed."
    );
    let task: Value = serde_json::from_str(&running.text()).expect("still running");
    assert_eq!(task["task"]["cancelled"], false, "{task}");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["tasks"][&delete]["cancelled"], true, "{body}");
    assert!(body["tasks"].get(&copy).is_none(), "{body}");
    assert_eq!(specific_status, 200, "{specific}");
    assert_eq!(specific["tasks"].as_array().expect("tasks").len(), 1);
    assert_eq!(specific["tasks"][0]["action"], "indices:data/write/reindex");
    assert_eq!(specific["tasks"][0]["cancelled"], true, "{specific}");
    assert!(
        specific["tasks"][0]["cancellation_time_millis"].is_u64(),
        "{specific}"
    );
    assert!(
        specific["tasks"][0].get("description").is_none(),
        "{specific}"
    );
    assert!(specific["tasks"][0].get("status").is_none(), "{specific}");
}

#[test]
fn bulk_cancel_checks_the_stock_cluster_action() {
    use crate::boot_security_dls::{USER, node_with, send};
    use oss_testkit::TempDir;

    let denied_dir = TempDir::new("bulk-cancel-denied");
    let denied = node_with(
        &denied_dir,
        r#"{"cluster_permissions":["cluster:monitor/tasks/lists"]}"#,
    );
    let refused = send(&denied, USER, "POST", "/_tasks/_cancel", None);
    assert_eq!(refused.0, 403, "{refused:?}");
    assert!(
        refused.1.contains("cluster:admin/tasks/cancel"),
        "{refused:?}"
    );

    let allowed_dir = TempDir::new("bulk-cancel-allowed");
    let allowed = node_with(
        &allowed_dir,
        r#"{"cluster_permissions":["cluster:admin/tasks/cancel"]}"#,
    );
    let granted = send(
        &allowed,
        USER,
        "POST",
        "/_tasks/_cancel?group_by=none",
        None,
    );
    assert_eq!(
        (granted.0, granted.1.as_str()),
        (200, r#"{"tasks":[]}"#),
        "{granted:?}"
    );
}
