//! A document action never borrows a different action's unrestricted scope.

use super::boot_security_dls::{USER, node_with, send, total};
use oss_testkit::TempDir;
use serde_json::{Value, json};

const EXPLAIN: &str = "indices:data/read/explain";
const TV: &str = "indices:data/read/tv";
const MTV: &str = "indices:data/read/mtv";
const SEARCH: &str = "indices:data/read/search";

fn role(action: &str, restriction: Value, search: bool) -> String {
    let mut grant = json!({"index_patterns":["docs*"],"allowed_actions":[action]});
    grant
        .as_object_mut()
        .expect("object")
        .extend(restriction.as_object().expect("object").clone());
    let mut permissions = vec![grant];
    if search {
        permissions.push(json!({"index_patterns":["docs*"],"allowed_actions":[SEARCH]}));
    }
    json!({"index_permissions": permissions}).to_string()
}

fn answer(n: &oss_node::boot::Node, action: &str, id: &str) -> (u16, Value) {
    let (path, body) = match action {
        EXPLAIN => (
            format!("/docs/_explain/{id}"),
            json!({"query":{"match_all":{}}}),
        ),
        TV => (
            format!("/docs/_termvectors/{id}"),
            json!({"field_statistics":false,"term_statistics":false}),
        ),
        MTV => (
            "/docs/_mtermvectors".to_owned(),
            json!({"parameters":{"field_statistics":false,"term_statistics":false},"docs":[{"_id":id}]}),
        ),
        _ => panic!("unknown action"),
    };
    let reply = send(n, USER, "POST", &path, Some(&body.to_string()));
    (reply.0, serde_json::from_str(&reply.1).expect("json"))
}

fn found(action: &str, reply: &(u16, Value), expected: bool) {
    match action {
        EXPLAIN => {
            assert_eq!(reply.0, if expected { 200 } else { 404 }, "{reply:?}");
            assert_eq!(reply.1["matched"], expected, "{reply:?}");
        }
        TV => {
            assert_eq!(reply.0, 200, "{reply:?}");
            assert_eq!(reply.1["found"], expected, "{reply:?}");
        }
        MTV => {
            assert_eq!(reply.0, 200, "{reply:?}");
            assert_eq!(reply.1["docs"][0]["found"], expected, "{reply:?}");
        }
        _ => panic!("unknown action"),
    }
    if !expected {
        assert!(!reply.1.to_string().contains("term_vectors"), "{reply:?}");
    }
}

fn dls(action: &str, search: bool) {
    let dir = TempDir::new("action-dls");
    let role = role(action, json!({"dls":r#"{"term":{"owner":"u"}}"#}), search);
    let n = node_with(&dir, &role);
    if action == EXPLAIN {
        for id in ["1", "3"] {
            let refused = answer(&n, action, id);
            assert_eq!(refused.0, 403, "DLS explanations are refused whole");
            assert_eq!(refused.1["error"]["type"], "security_exception");
        }
    } else {
        found(action, &answer(&n, action, "1"), true);
        found(action, &answer(&n, action, "3"), false);
    }
    let search_reply = send(&n, USER, "POST", "/docs/_search", Some("{}"));
    if search {
        assert_eq!(search_reply.0, 200, "{search_reply:?}");
        assert_eq!(
            total(&search_reply.1),
            3,
            "search's own scope stays unrestricted"
        );
    } else {
        assert_eq!(search_reply.0, 403, "{search_reply:?}");
    }
}

// docs/specs/security-action-scopes AC-1
#[test]
fn search_permission_does_not_lift_explain_dls() {
    dls(EXPLAIN, true);
}
#[test]
fn search_permission_does_not_lift_term_vectors_dls() {
    dls(TV, true);
}
#[test]
fn search_permission_does_not_lift_multi_term_vectors_dls() {
    dls(MTV, true);
}

// docs/specs/security-action-scopes AC-2
#[test]
fn an_explain_grant_does_not_require_a_search_grant() {
    let dir = TempDir::new("explain-only");
    let n = node_with(&dir, &role(EXPLAIN, json!({}), false));
    found(EXPLAIN, &answer(&n, EXPLAIN, "1"), true);
    assert_eq!(send(&n, USER, "POST", "/docs/_search", Some("{}")).0, 403);
}
#[test]
fn a_term_vectors_grant_does_not_require_a_search_grant() {
    dls(TV, false);
}
#[test]
fn a_multi_term_vectors_grant_does_not_require_a_search_grant() {
    dls(MTV, false);
}

// docs/specs/security-action-scopes AC-3
fn fields(action: &str, restriction: Value) {
    let dir = TempDir::new("action-fls");
    let n = node_with(&dir, &role(action, restriction, true));
    let reply = if action == EXPLAIN {
        send(
            &n,
            USER,
            "POST",
            "/docs/_explain/1",
            Some(r#"{"query":{"term":{"secret":"s1"}}}"#),
        )
    } else {
        let (status, body) = answer(&n, action, "1");
        (status, body.to_string())
    };
    if action == MTV {
        let body: Value = serde_json::from_str(&reply.1).expect("json");
        assert_eq!(
            body["docs"][0]["error"]["type"], "security_exception",
            "{reply:?}"
        );
    } else {
        assert_eq!(reply.0, 403, "{action}: {reply:?}");
    }
    assert!(!reply.1.contains("term_vectors"), "{reply:?}");
    assert!(!reply.1.contains("s1"), "{reply:?}");
}

#[test]
fn search_permission_does_not_lift_explain_fls() {
    fields(EXPLAIN, json!({"fls":["~secret"]}));
}
#[test]
fn search_permission_does_not_lift_explain_masking() {
    fields(EXPLAIN, json!({"masked_fields":["secret"]}));
}
#[test]
fn search_permission_does_not_lift_term_vectors_fls() {
    fields(TV, json!({"fls":["~secret"]}));
}
#[test]
fn search_permission_does_not_lift_term_vectors_masking() {
    fields(TV, json!({"masked_fields":["secret"]}));
}
#[test]
fn search_permission_does_not_lift_multi_term_vectors_fls() {
    fields(MTV, json!({"fls":["~secret"]}));
}
#[test]
fn search_permission_does_not_lift_multi_term_vectors_masking() {
    fields(MTV, json!({"masked_fields":["secret"]}));
}

fn unsafe_vectors(action: &str) {
    let dir = TempDir::new("dls-statistics");
    let n = node_with(
        &dir,
        &role(action, json!({"dls":r#"{"term":{"owner":"u"}}"#}), true),
    );
    for ask in [
        json!({}),
        json!({"field_statistics":true,"term_statistics":false}),
        json!({"field_statistics":false,"term_statistics":true}),
        json!({"doc":{"owner":"u","secret":"provided"},"field_statistics":false,"term_statistics":false}),
    ] {
        let (path, body) = if action == TV {
            ("/docs/_termvectors/1", ask)
        } else {
            (
                "/docs/_mtermvectors",
                json!({"parameters":ask,"docs":[{"_id":"1"}]}),
            )
        };
        let reply = send(&n, USER, "POST", path, Some(&body.to_string()));
        if action == TV {
            assert_eq!(reply.0, 403, "{reply:?}");
            let parsed: Value = serde_json::from_str(&reply.1).expect("json");
            assert_eq!(parsed["error"]["type"], "security_exception");
        } else {
            let parsed: Value = serde_json::from_str(&reply.1).expect("json");
            assert_eq!(
                parsed["docs"][0]["error"]["type"], "security_exception",
                "{reply:?}"
            );
        }
        assert!(!reply.1.contains("term_vectors"), "{reply:?}");
        assert!(!reply.1.contains("doc_count"), "{reply:?}");
        assert!(!reply.1.contains("doc_freq"), "{reply:?}");
    }
}

#[test]
fn dls_term_vectors_refuse_default_statistics_and_artificial_documents() {
    unsafe_vectors(TV);
}
#[test]
fn dls_multi_term_vectors_refuse_default_statistics_and_artificial_documents() {
    unsafe_vectors(MTV);
}

#[test]
fn dls_explain_refuses_corpus_statistics_in_scoring_queries() {
    let dir = TempDir::new("dls-explain-stats");
    let n = node_with(
        &dir,
        &role(EXPLAIN, json!({"dls":r#"{"term":{"owner":"u"}}"#}), true),
    );
    let reply = send(
        &n,
        USER,
        "POST",
        "/docs/_explain/1",
        Some(r#"{"query":{"term":{"kind":"a"}}}"#),
    );
    assert_eq!(reply.0, 403, "{reply:?}");
    let parsed: Value = serde_json::from_str(&reply.1).expect("json");
    assert_eq!(parsed["error"]["type"], "security_exception");
    assert!(!reply.1.contains("explanation"), "{reply:?}");
}

#[test]
fn dls_multi_term_vectors_keep_safe_items_and_refuse_unsafe_item_overrides() {
    let dir = TempDir::new("dls-mtv-overrides");
    let n = node_with(
        &dir,
        &role(MTV, json!({"dls":r#"{"term":{"owner":"u"}}"#}), false),
    );
    let body = json!({
        "parameters":{"field_statistics":false,"term_statistics":false},
        "docs":[
            {"_id":"1"},
            {"_id":"1","term_statistics":true},
            {"_id":"1","field_statistics":true},
            {"doc":{"owner":"u","secret":"provided"}},
            {"_id":"3"}
        ]
    });
    let reply = send(
        &n,
        USER,
        "POST",
        "/docs/_mtermvectors",
        Some(&body.to_string()),
    );
    assert_eq!(reply.0, 200, "{reply:?}");
    let parsed: Value = serde_json::from_str(&reply.1).expect("json");
    let docs = parsed["docs"].as_array().expect("docs");
    assert_eq!(docs.len(), 5);
    assert_eq!(docs[0]["found"], true);
    assert!(docs[0].get("term_vectors").is_some());
    for refused in &docs[1..4] {
        assert_eq!(
            refused["error"]["type"], "security_exception",
            "{refused:?}"
        );
        assert!(refused.get("term_vectors").is_none(), "{refused:?}");
    }
    assert_eq!(docs[4]["found"], false);
    assert!(docs[4].get("term_vectors").is_none());
    assert!(!reply.1.contains("doc_count"));
    assert!(!reply.1.contains("doc_freq"));
    assert!(!reply.1.contains("provided"));
}
