use super::*;

// docs/specs/get-version AC-1 to AC-3
#[test]
fn a_get_at_the_version_asked_answers_and_another_is_a_conflict() {
    let r = rig();
    put(&r, "/docs/_doc/a", r#"{"n":1}"#);
    put(&r, "/docs/_doc/a", r#"{"n":2}"#);
    for target in [
        "/docs/_doc/a?version=2",
        "/docs/_doc/a?version=2&version_type=internal",
        "/docs/_doc/a?version=2&version_type=external",
        "/docs/_doc/a?version=2&version_type=external_gte",
        "/docs/_source/a?version=2",
    ] {
        let reply = call(&r, "GET", target, None);
        assert_eq!(reply.status, 200, "{target}: {}", reply.text());
    }
    for target in [
        "/docs/_doc/a?version=1",
        "/docs/_doc/a?version=3&version_type=external",
        "/docs/_doc/a?version=3&version_type=external_gte",
        "/docs/_source/a?version=1",
    ] {
        let reply = call(&r, "GET", target, None);
        assert_eq!(reply.status, 409, "{target}: {}", reply.text());
        let error = &json_of(&reply)["error"];
        assert_eq!(
            error["type"], "version_conflict_engine_exception",
            "{target}"
        );
        assert_eq!(error["index"], "docs", "{target}");
        assert_eq!(error["index_uuid"], "docs-uuid", "{target}");
        assert_eq!(error["shard"], "0", "{target}");
    }
    let reason = json_of(&call(&r, "GET", "/docs/_doc/a?version=1", None))["error"]["reason"]
        .as_str()
        .expect("reason")
        .to_owned();
    assert_eq!(
        reason,
        "[a]: version conflict, current version [2] is different than the one provided [1]"
    );
    assert_eq!(call(&r, "HEAD", "/docs/_doc/a?version=1", None).status, 409);
    // A missing document is not found, not a conflict.
    assert_eq!(call(&r, "GET", "/docs/_doc/zz?version=7", None).status, 404);
}

// docs/specs/get-version AC-4
#[test]
fn a_bad_version_or_type_is_refused_before_any_read() {
    let r = rig();
    for (target, kind, text) in [
        (
            "/docs/_doc/a?version=x",
            "illegal_argument_exception",
            "Failed to parse long parameter [version] with value [x]",
        ),
        (
            "/docs/_doc/a?version=1&version_type=bogus",
            "illegal_argument_exception",
            "No version type match [bogus]",
        ),
        (
            "/docs/_doc/a?version=0",
            "action_request_validation_exception",
            "Validation Failed: 1: illegal version value [0] for version type [INTERNAL];",
        ),
        (
            "/docs/_doc/a?version=-1&version_type=external",
            "action_request_validation_exception",
            "Validation Failed: 1: illegal version value [-1] for version type [EXTERNAL];",
        ),
        (
            "/nope/_doc/a?version=0",
            "action_request_validation_exception",
            "Validation Failed: 1: illegal version value [0] for version type [INTERNAL];",
        ),
    ] {
        let reply = call(&r, "GET", target, None);
        assert_eq!(reply.status, 400, "{target}: {}", reply.text());
        let error = &json_of(&reply)["error"];
        assert_eq!(error["type"], kind, "{target}");
        assert_eq!(error["reason"], text, "{target}");
    }
    // Any version (-3) and version 0 with a client-supplied type are valid.
    put(&r, "/docs/_doc/a", r#"{"n":1}"#);
    assert_eq!(call(&r, "GET", "/docs/_doc/a?version=-3", None).status, 200);
    assert_eq!(
        call(
            &r,
            "GET",
            "/docs/_doc/a?version=0&version_type=external",
            None
        )
        .status,
        409
    );
}

// docs/specs/get-version AC-5
#[test]
fn a_multi_get_item_at_another_version_is_its_own_conflict() {
    let r = rig();
    put(&r, "/docs/_doc/a", r#"{"n":1}"#);
    put(&r, "/docs/_doc/a", r#"{"n":2}"#);
    put(&r, "/docs/_doc/b", r#"{"n":3}"#);
    let body = r#"{"docs":[
        {"_id":"a","version":2},
        {"_id":"a","version":"1"},
        {"_id":"a","version":3,"version_type":"external"},
        {"_id":"b","version":1,"version_type":"external_gte"},
        {"_id":"zz","version":9},
        {"_id":"b"}]}"#;
    let reply = call(&r, "POST", "/docs/_mget", Some(body));
    assert_eq!(reply.status, 200, "{}", reply.text());
    let docs = json_of(&reply)["docs"].clone();
    assert_eq!(docs[0]["found"], true, "{}", docs[0]);
    assert_eq!(docs[0]["_version"], 2);
    for (i, current, asked) in [(1, 2, 1), (2, 2, 3)] {
        let error = &docs[i]["error"];
        assert_eq!(error["type"], "version_conflict_engine_exception", "{i}");
        assert_eq!(
            error["reason"],
            format!(
                "[a]: version conflict, current version [{current}] is different than the one provided [{asked}]"
            )
        );
        assert_eq!(error["index"], "docs");
        assert_eq!(error["index_uuid"], "docs-uuid");
        assert_eq!(error["shard"], "0");
        assert_eq!(docs[i]["_id"], "a");
        assert!(docs[i].get("found").is_none(), "{}", docs[i]);
    }
    assert_eq!(docs[3]["found"], true, "b is at version 1: {}", docs[3]);
    assert_eq!(docs[4], json!({"_index":"docs","_id":"zz","found":false}));
    assert_eq!(docs[5]["found"], true);
    for (bad, text) in [
        (
            r#"{"docs":[{"_id":"a","version":1,"version_type":"bogus"}]}"#,
            "No version type match [bogus]",
        ),
        (
            r#"{"docs":[{"_id":"a","version":"x"}]}"#,
            "Failed to parse long value",
        ),
        (
            r#"{"docs":[{"_id":"a","version":true}]}"#,
            "Failed to parse long value",
        ),
    ] {
        let reply = call(&r, "POST", "/docs/_mget", Some(bad));
        assert_eq!(reply.status, 400, "{bad}: {}", reply.text());
        assert!(reply.text().contains(text), "{bad}: {}", reply.text());
    }
}
