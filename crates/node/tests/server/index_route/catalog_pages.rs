use super::*;
use serde_json::Value;

#[test]
fn catalog_pages_walk_named_projections() {
    let r = rig();
    for name in ["aa", "bb", "cc"] {
        assert_eq!(
            call(
                &r,
                "PUT",
                &format!("/{name}"),
                Some(r#"{"mappings":{"properties":{"t":{"type":"keyword"}}}}"#)
            )
            .status,
            200
        );
    }
    for path in [
        "/_mapping",
        "/_mappings",
        "/_mapping/field/t",
        "/_mappings/field/t",
        "/_settings",
        "/_settings/index.number_of_shards",
    ] {
        let mut uri = format!("{path}?size=1");
        let mut seen = Vec::new();
        for _ in 0..4 {
            let before = S3Op::ALL.map(|op| (op, r.store.meter().count(op)));
            let reply = call(&r, "GET", &uri, None);
            assert_eq!(reply.status, 200, "{uri}: {}", reply.text());
            for (op, n) in before {
                assert_eq!(
                    r.store.meter().count(op) - n,
                    u64::from(matches!(op, S3Op::Get | S3Op::List)),
                    "{op:?} {uri}"
                );
            }
            let result: Value = serde_json::from_str(&reply.text()).unwrap();
            for (name, row) in result["indices"].as_object().unwrap() {
                let named = call(&r, "GET", &format!("/{name}{path}"), None);
                let expected: Value = serde_json::from_str(&named.text()).unwrap();
                assert_eq!(*row, expected[name], "{uri}");
                seen.push(name.clone());
            }
            let Some(next) = result["next_token"].as_str() else {
                break;
            };
            uri = format!("{path}?size=1&next_token={next}");
        }
        assert_eq!(seen, ["aa", "bb", "cc"], "{path}");
    }
}
#[test]
fn catalog_pages_refuse_invalid_before_storage() {
    let r = rig();
    let before = ops(&r);
    for path in [
        "/_mapping?size=0",
        "/_mapping?size=17",
        "/_settings?size=no",
        "/_mapping?next_token=bad",
    ] {
        assert_eq!(call(&r, "GET", path, None).status, 400, "{path}");
    }
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let scope = oss_format::sha256_hex("/_mapping\0");
    for suffix in [
        "0:a\0b".to_owned(),
        format!("0:{}", "a".repeat(1025)),
        "1".to_owned(),
    ] {
        let token = URL_SAFE_NO_PAD.encode(format!("{scope}{suffix}"));
        let path = format!("/_mapping?next_token={token}");
        assert_eq!(call(&r, "GET", &path, None).status, 400);
    }
    assert_eq!(ops(&r), before);
}

#[test]
fn catalog_pages_cap_raw_work_and_recheck_scope() {
    let r = rig();
    for i in 0..17 {
        assert_eq!(call(&r, "PUT", &format!("/logs-{i:02}"), None).status, 200);
    }
    let before = S3Op::ALL.map(|op| (op, r.store.meter().count(op)));
    let first = call(&r, "GET", "/_mapping?size=16", None);
    let value: Value = serde_json::from_str(&first.text()).unwrap();
    assert_eq!(value["indices"].as_object().unwrap().len(), 16);
    for (op, n) in before {
        assert_eq!(
            r.store.meter().count(op) - n,
            match op {
                S3Op::Get => 16,
                S3Op::List => 1,
                _ => 0,
            },
            "{op:?}"
        );
    }
    let next = value["next_token"].as_str().unwrap();
    let before = ops(&r);
    let wrong = call(&r, "GET", &format!("/_settings?next_token={next}"), None);
    assert_eq!(wrong.status, 400);
    let scoped = support::request_with(
        r.server.local_addr(),
        "GET",
        "/_mapping",
        None,
        None,
        &[("securitytenant", "private")],
    );
    assert_eq!(scoped.status, 403);
    assert_eq!(ops(&r), before);
    let last = call(&r, "GET", &format!("/_mapping?next_token={next}"), None);
    let last: Value = serde_json::from_str(&last.text()).unwrap();
    assert!(last["next_token"].is_null());
    assert_eq!(last["indices"].as_object().unwrap().len(), 1);
    assert!(last["indices"]["logs-16"].is_object());
}

#[test]
fn catalog_pages_project_settings_defaults_and_skip_nonmatches() {
    let r = rig();
    assert_eq!(call(&r, "PUT", "/logs", None).status, 200);
    for selector in ["", "/index.number_of_shards", "/index.nonexistent"] {
        let path = format!("/_settings{selector}?flat_settings=true&include_defaults=true");
        let page = call(&r, "GET", &path, None);
        let got: Value = serde_json::from_str(&page.text()).unwrap();
        if selector.ends_with("nonexistent") {
            assert_eq!(got["indices"], serde_json::json!({}));
        } else {
            let named = call(&r, "GET", &format!("/logs{path}"), None);
            let expected: Value = serde_json::from_str(&named.text()).unwrap();
            assert_eq!(got["indices"], expected);
        }
    }
}
