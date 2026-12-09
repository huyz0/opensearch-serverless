use super::*;

#[test]
fn alias_mutation_timeouts_are_validated_before_storage() {
    let r = rig();
    let calls = || S3Op::ALL.map(|op| r.store.meter().count(op));
    let before = calls();
    for segment in ["_alias", "_aliases"] {
        for method in ["PUT", "POST", "DELETE"] {
            let path = format!("/a/{segment}/sample?timeout=badms&cluster_manager_timeout=bogus");
            let invalid = call(&r, method, &path, None);
            assert_eq!(invalid.status, 400, "{method} {path}: {}", invalid.text());
            let value: serde_json::Value = serde_json::from_str(&invalid.text()).unwrap();
            assert_eq!(value["error"]["type"], "illegal_argument_exception");
            assert_eq!(value["error"]["reason"], "failed to parse [badms]");
            assert_eq!(
                value["error"]["root_cause"][0]["reason"],
                "failed to parse [badms]"
            );
            assert_eq!(
                value["error"]["caused_by"]["type"],
                "number_format_exception"
            );
            assert_eq!(
                value["error"]["caused_by"]["reason"],
                "For input string: \"bad\""
            );
        }
    }
    let conflict = call(
        &r,
        "DELETE",
        "/a/_aliases/sample?cluster_manager_timeout=2s&master_timeout=1s",
        None,
    );
    let value: serde_json::Value = serde_json::from_str(&conflict.text()).unwrap();
    assert_eq!(conflict.status, 400);
    assert_eq!(value["error"]["type"], "parse_exception");
    assert_eq!(
        value["error"]["reason"],
        "Please only use one of the request parameters [master_timeout, cluster_manager_timeout]."
    );
    assert_eq!(calls(), before);
}

#[test]
fn alias_batch_checks_manager_timeout_before_ack_timeout_and_body() {
    let r = rig();
    let before = S3Op::ALL.map(|op| r.store.meter().count(op));
    let body = Some(r#"{"not_actions":[]}"#);
    let invalid = call(
        &r,
        "POST",
        "/_aliases?cluster_manager_timeout=nms&timeout=badms",
        body,
    );
    let value: serde_json::Value = serde_json::from_str(&invalid.text()).unwrap();
    assert_eq!(invalid.status, 400);
    assert_eq!(value["error"]["reason"], "failed to parse [nms]");
    assert_eq!(S3Op::ALL.map(|op| r.store.meter().count(op)), before);

    for (method, path, body) in [
        (
            "PUT",
            "/a/_alias/sample?timeout=1s&cluster_manager_timeout=2s",
            None,
        ),
        (
            "DELETE",
            "/a/_aliases/sample?timeout=-1&master_timeout=1s",
            None,
        ),
        (
            "POST",
            "/_aliases?timeout=1s",
            Some(r#"{"actions":[{"add":{"index":"a","alias":"sample"}}]}"#),
        ),
    ] {
        let reply = call(&r, method, path, body);
        assert_eq!((reply.status, reply.text().as_str()), (200, ACK));
    }
    assert_eq!(r.store.meter().count(S3Op::List), 0);
}

// AC-1
