use super::*;

#[test]
fn rethrottle_sync_only_accepts_unlimited() {
    let r = rig();
    for (rate, status) in [("1", 400), ("-1", 200)] {
        let path = format!("/docs/_delete_by_query?requests_per_second={rate}");
        let reply = call(&r, "POST", &path, Some(QUERY));
        assert_eq!(reply.status, status, "{}", reply.text());
        if status == 200 {
            assert!(reply.text().contains(r#""deleted":0"#), "{}", reply.text());
        }
    }
}

#[test]
fn rethrottle_owner_controls_a_live_background_task() {
    let r = rig();
    hold_hits(&r);
    r.matches.close();
    let start = call(
        &r,
        "POST",
        "/_reindex?wait_for_completion=false&requests_per_second=10",
        Some(&reindex("")),
    );
    let id = task_id(&start);
    let before = requests(&r);
    let remote = "/_reindex/other:42/_rethrottle?requests_per_second=12";
    assert_eq!(call(&r, "POST", remote, None).status, 409);
    let url = format!("/_reindex/{id}/_rethrottle?requests_per_second=25");
    let reply = call(&r, "POST", &url, None);
    assert_eq!(reply.status, 200, "{}", reply.text());
    let parsed: serde_json::Value = serde_json::from_str(&reply.text()).unwrap();
    assert_eq!(
        parsed["nodes"]["node-1"]["tasks"][&id]["status"]["requests_per_second"],
        25.0
    );
    assert!(
        reply.text().contains(r#""requests_per_second":25.0"#),
        "{}",
        reply.text()
    );
    for path in [
        url.replace("_reindex", "_update_by_query"),
        url.replace("_reindex", "_delete_by_query"),
    ] {
        assert_eq!(call(&r, "POST", &path, None).status, 404);
    }
    for bad in ["0", "-2", "NaN", "1000001", ""] {
        assert_eq!(
            call(&r, "POST", &url.replace("=25", &format!("={bad}")), None).status,
            400
        );
    }
    assert_eq!(requests(&r), before);
    r.matches.open();
    let result = finished(&r, &id);
    assert!(result.contains(r#""requests_per_second":25.0"#), "{result}");
    assert_eq!(call(&r, "POST", &url, None).status, 404);
}

#[test]
fn rethrottle_delete_rejects_a_different_owner() {
    let r = super::super::by_query_rig::rig_as("node-1");
    hold_hits(&r);
    r.matches.close();
    let id = task_id(&call_as(
        &r,
        "alice",
        "POST",
        "/docs/_delete_by_query?wait_for_completion=false",
        Some(QUERY),
    ));
    let uri = format!("/_delete_by_query/{id}/_rethrottle?requests_per_second=12");
    assert_eq!(call_as(&r, "bob", "POST", &uri, None).status, 404);
    assert_eq!(call_as(&r, "alice", "POST", &uri, None).status, 200);
    assert_eq!(
        call_as(&r, "alice", "POST", &uri.replace("=12", "=-1"), None).status,
        200
    );
    r.matches.open();
}
