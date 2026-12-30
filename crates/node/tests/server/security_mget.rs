//! Whole-batch authorization for multi-get, including body overrides.

use std::sync::Arc;

use oss_blob::{BlobStore, Emulator};
use oss_node::assemble::{Config, Running};
use serde_json::{Value, json};

use crate::assemble::{config, start_with};
use crate::support;

const ADMIN: &str = "admin:Adm1n!Password";
const USER: &str = "u:Zz9!longEnough";
const API: &str = "/_plugins/_security/api";
const MGET_ONLY: &str = r#"{"index_permissions":[{"index_patterns":["docs"],"allowed_actions":["indices:data/read/mget"]}]}"#;

fn send(node: &Running, who: &str, method: &str, path: &str, body: &Value) -> support::Reply {
    support::request_as(
        node.addr(),
        method,
        path,
        Some(body.to_string().as_bytes()),
        Some(who),
    )
}

fn put(node: &Running, path: &str, body: &Value) {
    let reply = send(node, ADMIN, "PUT", path, body);
    assert!(
        matches!(reply.status, 200 | 201),
        "{path}: {}",
        reply.text()
    );
}

fn node(role: &str) -> (Running, Arc<Emulator>) {
    node_with_audit(role, oss_node::security_setting::AuditSettings::none())
}

fn node_with_audit(
    role: &str,
    audit: oss_node::security_setting::AuditSettings,
) -> (Running, Arc<Emulator>) {
    let cfg = Config {
        publish_every: std::time::Duration::from_secs(3600),
        security: true,
        security_admin: Some((
            "admin".into(),
            bcrypt::hash("Adm1n!Password", 4).expect("hash"),
        )),
        security_bcrypt_cost: 4,
        security_audit: audit,
        ..config()
    };
    let (node, store) = start_with(cfg, 256 << 20);
    put(
        &node,
        &format!("{API}/internalusers/u"),
        &json!({"password":"Zz9!longEnough"}),
    );
    put(
        &node,
        &format!("{API}/roles/r"),
        &serde_json::from_str(role).expect("role"),
    );
    put(
        &node,
        &format!("{API}/rolesmapping/r"),
        &json!({"users":["u"]}),
    );
    put(&node, "/docs/_doc/1", &json!({"n":1}));
    put(&node, "/docs/_doc/2", &json!({"n":2}));
    (node, store)
}

// docs/specs/security-multi-get AC-1
#[test]
fn a_limited_multi_get_reader_keeps_order_missing_documents_and_source_selection() {
    let (node, _) = node(MGET_ONLY);
    for method in ["GET", "POST"] {
        for (path, body) in [
            (
                "/_mget",
                json!({"docs":[{"_index":"docs","_id":"2"},{"_index":"docs","_id":"missing"},{"_index":"docs","_id":"1","_source":false}]}),
            ),
            (
                "/docs/_mget",
                json!({"docs":[{"_id":"2"},{"_id":"missing"},{"_id":"1","_source":false}]}),
            ),
        ] {
            let reply = send(&node, USER, method, path, &body);
            assert_eq!(reply.status, 200, "{method} {path}: {}", reply.text());
            let got: Value = serde_json::from_str(&reply.text()).expect("json");
            assert_eq!(got["docs"][0]["_id"], "2");
            assert_eq!(got["docs"][0]["_source"], json!({"n":2}));
            assert_eq!(got["docs"][1]["found"], false);
            assert_eq!(got["docs"][2]["_id"], "1");
            assert!(got["docs"][2].get("_source").is_none());
        }
        let ids = send(
            &node,
            USER,
            method,
            "/docs/_mget?_source_excludes=n",
            &json!({"ids":["1"]}),
        );
        assert_eq!(ids.status, 200, "{}", ids.text());
        let got: Value = serde_json::from_str(&ids.text()).expect("json");
        assert_eq!(got["docs"][0]["_source"], json!({}));
    }
    let single = support::request_as(node.addr(), "GET", "/docs/_doc/1", None, Some(USER));
    assert_eq!(single.status, 403, "mget is not a single-get grant");
}

// docs/specs/security-multi-get AC-2
#[test]
fn a_denied_body_override_refuses_every_item_without_store_traffic() {
    let (node, store) = node(MGET_ONLY);
    // Prime the caller and policy, then measure the refusal, not policy loading.
    let info = support::request_as(
        node.addr(),
        "GET",
        "/_plugins/_security/authinfo",
        None,
        Some(USER),
    );
    assert_eq!(info.status, 200);
    let before = (
        store.meter().total(),
        store.meter().bytes_read(),
        store.meter().bytes_written(),
    );
    for path in ["/_mget", "/docs/_mget"] {
        let reply = send(
            &node,
            USER,
            "POST",
            path,
            &json!({"docs":[{"_index":"docs","_id":"1"},{"_index":"payroll","_id":"secret"}]}),
        );
        assert_eq!(reply.status, 403, "{}", reply.text());
        assert!(!reply.text().contains("_source"));
    }
    assert_eq!(
        (
            store.meter().total(),
            store.meter().bytes_read(),
            store.meter().bytes_written()
        ),
        before
    );
}

// docs/specs/security-multi-get AC-4
#[test]
fn another_actions_unrestricted_grant_cannot_remove_mget_restrictions() {
    let (node, _) = node(
        r#"{"index_permissions":[{"index_patterns":["docs"],"allowed_actions":["indices:data/read/search"]},{"index_patterns":["docs"],"allowed_actions":["indices:data/read/mget"],"masked_fields":["n"]}]}"#,
    );
    for source in [true, false] {
        let reply = send(
            &node,
            USER,
            "POST",
            "/_mget",
            &json!({"docs":[{"_index":"docs","_id":"1","_source":source}]}),
        );
        assert_eq!(reply.status, 501, "{}", reply.text());
        let got: Value = serde_json::from_str(&reply.text()).expect("json");
        assert_eq!(got["error"]["type"], "unsupported_operation_exception");
    }
}

// docs/specs/security-multi-get AC-1, AC-4
#[test]
fn get_and_search_grants_cannot_substitute_for_the_multi_get_action() {
    let (node, _) = node(
        r#"{"index_permissions":[{"index_patterns":["docs"],"allowed_actions":["indices:data/read/get","indices:data/read/search"]}]}"#,
    );
    let single = support::request_as(node.addr(), "GET", "/docs/_doc/1", None, Some(USER));
    assert_eq!(single.status, 200, "{}", single.text());
    let got = send(
        &node,
        USER,
        "POST",
        "/_mget",
        &json!({"docs":[{"_index":"docs","_id":"1"}]}),
    );
    assert_eq!(got.status, 403, "{}", got.text());
}

// docs/specs/security-multi-get AC-4
#[test]
fn every_document_or_field_restriction_is_an_explicit_multi_get_refusal() {
    let (node, store) = node(MGET_ONLY);
    for restriction in [
        json!({"dls":"{\"term\":{\"n\":2}}"}),
        json!({"fls":["~n"]}),
        json!({"masked_fields":["n"]}),
    ] {
        let mut permission =
            json!({"index_patterns":["docs"],"allowed_actions":["indices:data/read/mget"]});
        permission
            .as_object_mut()
            .expect("object")
            .extend(restriction.as_object().expect("object").clone());
        put(
            &node,
            &format!("{API}/roles/r"),
            &json!({"index_permissions":[permission]}),
        );
        let info = support::request_as(
            node.addr(),
            "GET",
            "/_plugins/_security/authinfo",
            None,
            Some(USER),
        );
        assert_eq!(info.status, 200);
        let before = (
            store.meter().total(),
            store.meter().bytes_read(),
            store.meter().bytes_written(),
        );
        for source in [false, true] {
            let got = send(
                &node,
                USER,
                "POST",
                "/_mget?refresh=true",
                &json!({"docs":[{"_index":"docs","_id":"1","_source":source}]}),
            );
            assert_eq!(got.status, 501, "{}", got.text());
            assert!(!got.text().contains("_source"));
        }
        assert_eq!(
            (
                store.meter().total(),
                store.meter().bytes_read(),
                store.meter().bytes_written()
            ),
            before
        );
    }
}

// docs/specs/security-multi-get AC-4
#[test]
fn all_access_does_not_erase_a_conflicting_field_scope() {
    let (node, _) = node(
        r#"{"index_permissions":[{"index_patterns":["docs"],"allowed_actions":["indices:data/read/mget"],"masked_fields":["n"]}]}"#,
    );
    put(
        &node,
        &format!("{API}/rolesmapping/all_access"),
        &json!({"users":["u"]}),
    );
    let got = send(
        &node,
        USER,
        "POST",
        "/_mget",
        &json!({"docs":[{"_index":"docs","_id":"1"}]}),
    );
    assert!(matches!(got.status, 403 | 501), "{}", got.text());
    assert!(!got.text().contains("_source"));
}

// docs/specs/security-multi-get AC-5
#[test]
fn a_local_permission_removal_refuses_a_previously_warm_multi_get() {
    let (node, _) = node(MGET_ONLY);
    let body = json!({"ids":["1"]});
    assert_eq!(send(&node, USER, "POST", "/docs/_mget", &body).status, 200);
    put(&node, &format!("{API}/roles/r"), &json!({}));
    let got = send(&node, USER, "POST", "/docs/_mget", &body);
    assert_eq!(got.status, 403, "{}", got.text());
    assert!(!got.text().contains("_source"));
}

// docs/specs/security-multi-get AC-6
#[test]
fn a_body_refusal_is_audited_without_credentials_query_or_body() {
    let dir = oss_testkit::TempDir::new("mget-audit");
    let path = dir.path().join("audit.jsonl");
    let mut audit = oss_node::security_setting::AuditSettings::default();
    audit.file = Some(path.display().to_string());
    let (node, _) = node_with_audit(MGET_ONLY, audit);
    let got = send(
        &node,
        USER,
        "POST",
        "/_mget?routing=query-do-not-log",
        &json!({"docs":[{"_index":"denied","_id":"body-do-not-log"}]}),
    );
    assert_eq!(got.status, 403, "{}", got.text());
    put(
        &node,
        &format!("{API}/roles/r"),
        &json!({"index_permissions":[{"index_patterns":["docs"],"allowed_actions":["indices:data/read/mget"],"masked_fields":["n"]}]}),
    );
    let restricted = send(
        &node,
        USER,
        "POST",
        "/docs/_mget?routing=query-do-not-log",
        &json!({"ids":["body-do-not-log"]}),
    );
    assert_eq!(restricted.status, 501, "{}", restricted.text());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    let text = loop {
        let mut bytes = [0u8; 8192];
        let n = std::fs::File::open(&path)
            .and_then(|mut file| std::io::Read::read(&mut file, &mut bytes))
            .unwrap_or(0);
        // ALLOC: the fixture reads at most 8 KiB of its two audit events.
        let text = String::from_utf8_lossy(&bytes[..n]).into_owned();
        if text
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .any(|event| event["audit_request_status"] == 501)
        {
            break text;
        }
        assert!(std::time::Instant::now() < deadline, "audit line deadline");
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    assert!(text.contains("MISSING_PRIVILEGES"), "{text}");
    for status in [403, 501] {
        assert!(
            text.lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .any(|event| event["audit_category"] == "MISSING_PRIVILEGES"
                    && event["audit_request_status"] == status),
            "{text}"
        );
    }
    assert!(text.contains("/_mget"), "{text}");
    for secret in [
        "Zz9!longEnough",
        "Adm1n!Password",
        "Authorization",
        "query-do-not-log",
        "body-do-not-log",
    ] {
        assert!(!text.contains(secret), "{text}");
    }
}

// docs/specs/security-multi-get AC-2
#[test]
fn warm_multi_get_batches_add_no_policy_requests_or_bytes() {
    let (node, store) = node(MGET_ONLY);
    let warm = send(&node, USER, "POST", "/docs/_mget", &json!({"ids":["1"]}));
    assert_eq!(warm.status, 200, "{}", warm.text());
    let before = store.meter().total();
    let kinds = oss_blob::S3Op::ALL.map(|op| store.meter().count(op));
    let bytes = (store.meter().bytes_read(), store.meter().bytes_written());
    for count in [1, 100] {
        let got = send(
            &node,
            USER,
            "POST",
            "/docs/_mget",
            &json!({"ids":vec!["1";count]}),
        );
        assert_eq!(got.status, 200, "{}", got.text());
        let body: Value = serde_json::from_str(&got.text()).expect("json");
        assert_eq!(body["docs"].as_array().expect("documents").len(), count);
    }
    assert_eq!(oss_blob::S3Op::ALL.map(|op| store.meter().count(op)), kinds);
    assert_eq!(
        (store.meter().bytes_read(), store.meter().bytes_written()),
        bytes
    );
    oss_testkit::budget::check(
        "security.mget.warm.requests",
        store.meter().total().saturating_sub(before),
        "one and 100 warm cached documents",
    );
}

// docs/specs/serverless-clusters AC-14
#[test]
fn a_secured_multi_get_refuses_another_clusters_name_on_its_own() {
    // docs: slot 7538 (a); globex: 12846 (b).
    let (node, _) = node(
        r#"{"index_permissions":[{"index_patterns":["docs","globex_x"],"allowed_actions":["indices:data/read/mget"]}]}"#,
    );
    put(
        &node,
        "/_cluster/settings",
        &json!({"persistent":{
            "serverless.clusters.origins":"a=http://10.0.0.1:9200,b=http://10.0.0.2:9200",
            "serverless.clusters.self":"a",
            "serverless.clusters.slots":"1;_;0-8000=a;8001-16383=b"
        }}),
    );
    let reply = send(
        &node,
        USER,
        "POST",
        "/_mget",
        &json!({"docs":[{"_index":"globex_x","_id":"1"},{"_index":"docs","_id":"1"}]}),
    );
    assert_eq!(reply.status, 200, "{}", reply.text());
    let answer: Value = serde_json::from_str(&reply.text()).expect("json");
    let refused = answer["docs"][0].to_string();
    assert!(
        refused.contains("another serverless cluster holds"),
        "{answer}"
    );
    assert_eq!(answer["docs"][1]["found"], true, "{answer}");
}
