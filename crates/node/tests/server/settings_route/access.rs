use super::*;
use oss_blob::S3Op;
use oss_node::descriptor_routes::DescriptorRoutes;
use oss_node::writer::Routes;
use oss_writer::bulk::WriteBlock;

fn change(r: &Rig, method: &str, path: &str, writes: u64) {
    let before = S3Op::ALL.map(|op| (op, r.store.meter().count(op)));
    let reply = call(r, method, path, None);
    assert_eq!(reply.status, 200, "{path} {}", reply.text());
    let v: serde_json::Value = serde_json::from_str(&reply.text()).unwrap();
    assert_eq!(v["acknowledged"], true);
    assert_eq!(v["shards_acknowledged"], false);
    if path.contains("/_block/") {
        assert_eq!(
            v["indices"],
            serde_json::json!([{"name":"a","blocked":true}])
        );
    } else if path.ends_with("_close") {
        assert_eq!(v["indices"], serde_json::json!({"a":{"closed":true}}));
    } else {
        assert!(v.get("indices").is_none());
    }
    for (op, count) in before {
        let delta = r.store.meter().count(op).checked_sub(count).unwrap();
        match op {
            S3Op::Get => assert_eq!(delta, 1, "{path}"),
            S3Op::Put => assert_eq!(delta, writes),
            _ => assert_eq!(delta, 0, "{op:?}"),
        }
    }
}

#[test]
fn access_state_preserves_independent_blocks() {
    let r = rig();
    let routes = DescriptorRoutes::new(descriptors(&r.store), BUF);
    let state = || {
        let idx = routes.index("a").unwrap();
        (idx.read_block, idx.write_block)
    };
    let initial = stored(&r).1;
    change(&r, "POST", "/a/_open", 0);
    change(&r, "POST", "/a/_close", 1);
    change(&r, "POST", "/a/_close", 0);
    assert_eq!(stored(&r).1, initial.saturating_add(1));
    assert_eq!(state(), (true, WriteBlock::Full));
    change(&r, "PUT", "/a/_block/write", 1);
    change(&r, "POST", "/a/_open", 1);
    assert_eq!(state(), (false, WriteBlock::Full));
    change(&r, "PUT", "/a/_block/read", 1);
    change(&r, "POST", "/a/_close", 1);
    assert_eq!(
        call(
            &r,
            "PUT",
            "/a/_settings",
            Some(r#"{"index.blocks.write":false}"#)
        )
        .status,
        200
    );
    assert_eq!(state(), (true, WriteBlock::Full));
    change(&r, "POST", "/a/_open", 1);
    assert_eq!(state(), (true, WriteBlock::None));
    assert!(!stored(&r).0.contains("index.serverless.closed"));
}

#[test]
fn access_state_blocks_and_retries() {
    let r = rig();
    for name in ["read", "write", "read_only", "metadata"] {
        let path = format!("/a/_block/{name}");
        change(&r, "PUT", &path, 1);
        change(&r, "PUT", &path, 0);
        assert_eq!(
            r.settings
                .index_setting("a", &format!("index.blocks.{name}"))
                .unwrap()
                .as_deref(),
            Some("true")
        );
    }
    let old = stored(&r);
    for verb in ["open", "close"] {
        assert_eq!(call(&r, "POST", &format!("/a/_{verb}"), None).status, 403);
    }
    assert_eq!(stored(&r), old);
}

#[test]
fn access_state_rejects_expansion_and_unsupported_inputs() {
    let r = rig();
    let before = S3Op::ALL.map(|op| r.store.meter().count(op));
    for path in [
        "/a/_block/bogus",
        "/a/_block/read_only_allow_delete",
        "/a,b/_block/write",
        "/*/_block/read",
    ] {
        assert_eq!(call(&r, "PUT", path, None).status, 400, "{path}");
    }
    for path in ["/_all/_close", "/a*/_open", "/a,b/_close"] {
        assert_eq!(call(&r, "POST", path, None).status, 400, "{path}");
    }
    assert_eq!(call(&r, "POST", "/a/_close", Some("{}")).status, 400);
    assert_eq!(before, S3Op::ALL.map(|op| r.store.meter().count(op)));
    assert_eq!(call(&r, "POST", "/missing/_close", None).status, 404);
    assert_eq!(call(&r, "PUT", "/a/_alias/alias", None).status, 200);
    assert_eq!(call(&r, "POST", "/alias/_close", None).status, 404);
    assert_eq!(
        call(
            &r,
            "PUT",
            "/a/_settings",
            Some(r#"{"index.serverless.closed":true}"#)
        )
        .status,
        400
    );
}

#[test]
fn access_state_refuses_during_snapshot_restore() {
    let r = rig();
    let marked = oss_format::mark_restoring(None).unwrap();
    let mut record = oss_format::IndexRecord::new("restoring", "uuid", 1);
    record.settings = &marked;
    descriptors(&r.store)
        .create(&record, 1, &mut vec![0; BUF])
        .unwrap();
    let puts = r.store.meter().count(S3Op::Put);
    for (verb, path) in [
        ("POST", "/restoring/_open"),
        ("POST", "/restoring/_close"),
        ("PUT", "/restoring/_block/write"),
    ] {
        let reply = call(&r, verb, path, None);
        assert_eq!(reply.status, 409, "{path} {}", reply.text());
        assert!(reply.text().contains("restor"));
    }
    assert_eq!(r.store.meter().count(S3Op::Put), puts);
    assert_eq!(version(&r, "restoring"), Some(1));
}
