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
