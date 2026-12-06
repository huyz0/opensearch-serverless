//! Stock root index deletion and pre-mutation option validation.

use super::*;

#[test]
fn root_delete_requires_an_index_and_reuses_the_named_mutation() {
    let root = rig();
    let snapshot = |r: &Rig| S3Op::ALL.map(|op| r.store.meter().count(op));
    let before = snapshot(&root);
    for path in ["/", "/?index="] {
        let reply = delete(&root, path);
        assert_eq!(reply.status, 400, "{path}: {}", reply.text());
        let error: serde_json::Value = serde_json::from_slice(&reply.body).expect("error");
        assert_eq!(
            error["error"]["type"],
            "action_request_validation_exception"
        );
        assert_eq!(
            error["error"]["reason"],
            "Validation Failed: 1: index / indices is missing;"
        );
    }
    assert_eq!(snapshot(&root), before);

    let by_path = rig();
    let change = |r: &Rig, target| {
        create(r, "selected", "selected-id", 1);
        create(r, "other", "other-id", 1);
        let before = snapshot(r);
        let reply = delete(r, target);
        assert_eq!(reply.status, 200, "{target}: {}", reply.text());
        assert_eq!(reply.text(), r#"{"acknowledged":true}"#);
        let after = snapshot(r);
        assert!(
            descriptors(r)
                .get("selected", &mut vec![0; BUF])
                .expect("read")
                .is_none()
        );
        assert!(
            descriptors(r)
                .get("other", &mut vec![0; BUF])
                .expect("read")
                .is_some()
        );
        std::array::from_fn::<_, { S3Op::ALL.len() }, _>(|i| after[i] - before[i])
    };
    assert_eq!(
        change(&root, "/?index=selected"),
        change(&by_path, "/selected")
    );
    let required = delete(
        &root,
        "/?index=selected&ignore_unavailable=true&allow_no_indices=false",
    );
    assert_eq!(required.status, 404, "{}", required.text());
    let error: serde_json::Value = serde_json::from_slice(&required.body).expect("error");
    assert_eq!(error["error"]["resource.type"], "index_expression");
    assert_eq!(error["error"]["resource.id"], "selected");
    let missing = delete(&root, "/?index=selected&ignore_unavailable=true");
    assert_eq!(
        (missing.status, missing.text().as_str()),
        (200, r#"{"acknowledged":true}"#)
    );
}

#[test]
fn invalid_index_delete_options_refuse_before_the_mutation() {
    let cases = [
        (
            "timeout=bogus",
            "illegal_argument_exception",
            "failed to parse [bogus]",
        ),
        (
            "timeout=-5ms",
            "illegal_argument_exception",
            "negative durations are not supported",
        ),
        (
            "cluster_manager_timeout=5",
            "illegal_argument_exception",
            "unit is missing or unrecognized",
        ),
        (
            "master_timeout=1s&cluster_manager_timeout=1s",
            "parse_exception",
            "Please only use one of the request parameters",
        ),
        (
            "ignore_unavailable=maybe",
            "illegal_argument_exception",
            "Could not convert [ignore_unavailable] to boolean",
        ),
        (
            "allow_no_indices=maybe",
            "illegal_argument_exception",
            "Could not convert [allow_no_indices] to boolean",
        ),
        (
            "ignore_throttled=maybe",
            "illegal_argument_exception",
            "Could not convert [ignore_throttled] to boolean",
        ),
        (
            "expand_wildcards=bogus",
            "illegal_argument_exception",
            "No valid expand wildcard value [bogus]",
        ),
        (
            "expand_wildcards=open,,closed",
            "illegal_argument_exception",
            "No valid expand wildcard value []",
        ),
        (
            "expand_wildcards=,open",
            "illegal_argument_exception",
            "No valid expand wildcard value []",
        ),
        (
            "ignore_unavailable=%C2%A0",
            "illegal_argument_exception",
            "Could not convert [ignore_unavailable] to boolean",
        ),
    ];
    let r = rig();
    create(&r, "keep", "keep-id", 1);
    let counts = || S3Op::ALL.map(|op| r.store.meter().count(op));
    let before = counts();
    for (option, kind, reason) in cases {
        for path in [format!("/?index=keep&{option}"), format!("/keep?{option}")] {
            let invalid = delete(&r, &path);
            assert_eq!(invalid.status, 400, "{path}: {}", invalid.text());
            let body: serde_json::Value = serde_json::from_slice(&invalid.body).expect("error");
            assert_eq!(body["error"]["type"], kind, "{path}");
            assert!(
                body["error"]["reason"]
                    .as_str()
                    .expect("reason")
                    .contains(reason),
                "{path}: {body}"
            );
        }
    }
    assert_eq!(counts(), before);
    assert!(
        descriptors(&r)
            .get("keep", &mut vec![0; BUF])
            .expect("read")
            .is_some()
    );
}
