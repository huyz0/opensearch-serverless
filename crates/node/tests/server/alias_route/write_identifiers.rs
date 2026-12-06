use super::*;

#[test]
fn alias_write_identifiers_can_come_from_the_body_or_query() {
    let r = rig();
    let counts = || S3Op::ALL.map(|op| r.store.meter().count(op));
    let against = counts();
    let baseline = call(&r, "PUT", "/a/_alias/baseline", None);
    assert_eq!(baseline.status, 200, "{}", baseline.text());
    let after = counts();
    let expected: [_; S3Op::ALL.len()] = std::array::from_fn(|i| after[i] - against[i]);
    for (method, path, body, alias) in [
        (
            "PUT",
            "/_alias/put-single",
            Some(r#"{"index":"a"}"#),
            "put-single",
        ),
        (
            "POST",
            "/_alias/post-single",
            Some(r#"{"index":"a"}"#),
            "post-single",
        ),
        (
            "PUT",
            "/_aliases/put-plural",
            Some(r#"{"index":"a"}"#),
            "put-plural",
        ),
        (
            "POST",
            "/_aliases/post-plural",
            Some(r#"{"index":"a"}"#),
            "post-plural",
        ),
        (
            "PUT",
            "/a/_alias",
            Some(r#"{"alias":"short-single"}"#),
            "short-single",
        ),
        (
            "PUT",
            "/a/_aliases",
            Some(r#"{"alias":"short-plural"}"#),
            "short-plural",
        ),
        (
            "PUT",
            "/_alias",
            Some(r#"{"index":"a","alias":"root"}"#),
            "root",
        ),
        ("PUT", "/_alias?index=a&name=query", None, "query"),
        ("PUT", "/a/_alias/path?index=b&name=ignored", None, "path"),
    ] {
        let before = counts();
        let reply = call(&r, method, path, body);
        assert_eq!(
            (reply.status, reply.text().as_str()),
            (200, ACK),
            "{method} {path}"
        );
        let after = counts();
        let actual: [_; S3Op::ALL.len()] = std::array::from_fn(|i| after[i] - before[i]);
        assert_eq!(actual, expected, "{method} {path}");
        assert_eq!(
            members(&r, alias),
            serde_json::json!({"a":{"aliases":{(alias):{}}}})
        );
    }
    let null_defaults = call(
        &r,
        "PUT",
        "/a/_alias/null-defaults",
        Some(r#"{"index":null,"alias":null,"future_option":null,"is_write_index":"true"}"#),
    );
    assert_eq!(
        (null_defaults.status, null_defaults.text().as_str()),
        (200, ACK)
    );
    assert_eq!(
        members(&r, "null-defaults"),
        serde_json::json!({"a":{"aliases":{"null-defaults":{"is_write_index":true}}}})
    );
    let reply = call(
        &r,
        "PUT",
        "/a/_alias/original?name=ignored",
        Some(r#"{"index":"b","alias":"override","is_write_index":true}"#),
    );
    assert_eq!((reply.status, reply.text().as_str()), (200, ACK));
    assert_eq!(
        members(&r, "override"),
        serde_json::json!({"b":{"aliases":{"override":{"is_write_index":true}}}})
    );
    assert_eq!(call(&r, "GET", "/_alias/original", None).status, 404);
    assert_eq!(r.store.meter().count(S3Op::List), 0);
}

#[test]
fn alias_write_identifiers_refuse_missing_names_and_unknown_body_fields_before_store_access() {
    let r = rig();
    let counts = || S3Op::ALL.map(|op| r.store.meter().count(op));
    let before = counts();
    for (path, body, reason) in [
        ("/_alias", None, "[indices] can't be empty"),
        ("/a/_alias", None, "[alias] can't be empty string"),
        (
            "/_alias/name",
            Some(r#"{"index":"a","unknown":true}"#),
            "unknown field [unknown]",
        ),
        ("/a/_alias/name", Some("   "), "No index alias is specified"),
    ] {
        let reply = call(&r, "PUT", path, body);
        assert_eq!(reply.status, 400, "{path}: {}", reply.text());
        let error: serde_json::Value = serde_json::from_slice(&reply.body).expect("JSON");
        assert_eq!(error["error"]["reason"], reason);
    }
    let large = format!("{{\"unused\":[{}0]}}", "0,".repeat(30_000));
    let reply = call(&r, "PUT", "/a/_alias/unknown-array", Some(&large));
    assert_eq!(reply.status, 400, "{}", reply.text());
    assert!(reply.text().contains("unknown field [unused]"));
    assert_eq!(counts(), before);
}
