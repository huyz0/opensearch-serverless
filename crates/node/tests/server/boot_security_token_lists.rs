//! An API token made from stock's permission lists acts with exactly those permissions on a
//! booted node (docs/specs/security-parity/SPEC.md).

use crate::boot_security_dls::{admin, node_with, send, total};

use oss_testkit::TempDir;

const API: &str = "/_plugins/_security/api";

fn bearer(token: &str) -> String {
    format!("raw:Bearer {token}")
}

// docs/specs/security-parity AC-84
#[test]
fn a_token_with_permission_lists_reads_only_what_they_grant() {
    let dir = TempDir::new("boot-token-lists");
    let n = node_with(&dir, "{}");
    assert_eq!(admin(&n, "PUT", "/other", None).0, 200);
    let made = admin(
        &n,
        "POST",
        &format!("{API}/apitokens"),
        Some(
            r#"{"name":"ci","cluster_permissions":["cluster:monitor/health"],
                "index_permissions":[{"index_pattern":["docs"],"allowed_actions":["read"]}]}"#,
        ),
    );
    assert_eq!(made.0, 200, "{made:?}");
    let made: serde_json::Value = serde_json::from_str(&made.1).expect("json");
    let token = bearer(made["token"].as_str().expect("token"));
    let found = send(
        &n,
        &token,
        "POST",
        "/docs/_search",
        Some(r#"{"track_total_hits":true}"#),
    );
    assert_eq!(found.0, 200, "{found:?}");
    assert_eq!(total(&found.1), 3, "{found:?}");
    assert_eq!(send(&n, &token, "GET", "/_cluster/health", None).0, 200);
    for (method, target, body) in [
        ("POST", "/other/_search", Some("{}")),
        ("PUT", "/docs/_doc/9", Some(r#"{"n":1}"#)),
        ("GET", "/_cluster/settings", None),
    ] {
        let refused = send(&n, &token, method, target, body);
        assert_eq!(refused.0, 403, "{method} {target}: {refused:?}");
    }
    // A list that would grant everything is administrator access and is refused.
    let all = admin(
        &n,
        "POST",
        &format!("{API}/apitokens"),
        Some(
            r#"{"name":"all","cluster_permissions":["*"],"index_permissions":[{"index_pattern":["*"],"allowed_actions":["*"]}]}"#,
        ),
    );
    assert_eq!(all.0, 400, "{all:?}");
    // So is a list that reaches the certificate administration actions.
    let certs = admin(
        &n,
        "POST",
        &format!("{API}/apitokens"),
        Some(
            r#"{"name":"certs","cluster_permissions":["*"],"index_permissions":[{"index_pattern":["docs"],"allowed_actions":["read"]}]}"#,
        ),
    );
    assert_eq!(certs.0, 400, "{certs:?}");
}
