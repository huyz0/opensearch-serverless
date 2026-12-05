//! docs/specs/security-complete slice 9: the audit log on a booted node.

use super::support;
use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;
use std::io::BufRead;

const ADMIN: &str = "admin:Adm1n!Password";
const API: &str = "/_plugins/_security/api";

fn boot(dir: &TempDir, categories: Option<&str>) -> (Node, std::path::PathBuf) {
    let root = dir.path().display().to_string();
    let log = dir.path().join("audit.log");
    let file = log.display().to_string();
    let hash = bcrypt::hash("Adm1n!Password", 4).expect("hash");
    let lookup = |key: &str| match key {
        "OSS_SECURITY_ADMIN_USER" => Some("admin".to_owned()),
        "OSS_SECURITY_ADMIN_HASH" => Some(hash.clone()),
        "OSS_SECURITY_AUDIT_FILE" => Some(file.clone()),
        "OSS_SECURITY_AUDIT_CATEGORIES" => categories.map(str::to_owned),
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".to_owned()),
        _ => None,
    };
    let node = start(&NodeConfig::from_lookup(lookup).expect("valid")).expect("starts");
    (node, log)
}

fn send(n: &Node, who: &str, method: &str, target: &str, body: Option<&str>) -> (u16, String) {
    let r = support::request_as(n.addr(), method, target, body.map(str::as_bytes), Some(who));
    (r.status, r.text())
}

fn lines(log: &std::path::Path, want: usize) -> Vec<String> {
    let until = std::time::Instant::now()
        .checked_add(std::time::Duration::from_secs(5))
        .unwrap();
    loop {
        let got: Vec<String> = std::fs::File::open(log)
            .map(|f| {
                std::io::BufReader::new(f)
                    .lines()
                    .map_while(Result::ok)
                    .collect()
            })
            .unwrap_or_default();
        if got.len() >= want || std::time::Instant::now() > until {
            return got;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

// docs/specs/security-complete AC-47
#[test]
fn a_refused_login_is_audited_without_secrets() {
    let dir = TempDir::new("boot-audit-login");
    let (n, log) = boot(&dir, None);
    let r = send(&n, "admin:wrong-Password1", "GET", "/_cluster/health", None);
    assert_eq!(r.0, 401, "{r:?}");
    let got = lines(&log, 1);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(
        got[0].contains(r#""audit_category":"FAILED_LOGIN""#),
        "{got:?}"
    );
    assert!(
        got[0].contains(r#""audit_request_effective_user":"admin""#),
        "{got:?}"
    );
    assert!(got[0].contains("/_cluster/health"), "{got:?}");
    assert!(!got[0].contains("wrong-Password1"), "{got:?}");
    assert!(!got[0].contains("Authorization"), "{got:?}");
    // A request with no credentials is a failed login too.
    let r = support::request_as(n.addr(), "GET", "/_cluster/health", None, None);
    assert_eq!(r.status, 401);
    let got = lines(&log, 2);
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got[1].contains("FAILED_LOGIN"), "{got:?}");
    assert!(
        got[1].contains("\"audit_request_effective_user\":\"\""),
        "{got:?}"
    );
}

// docs/specs/security-complete AC-48
#[test]
fn a_refused_route_is_audited() {
    let dir = TempDir::new("boot-audit-route");
    let (n, log) = boot(&dir, None);
    let put = send(
        &n,
        ADMIN,
        "PUT",
        &format!("{API}/internalusers/u"),
        Some(r#"{"password":"Zz9!longEnough"}"#),
    );
    assert!(put.0 == 200 || put.0 == 201, "{put:?}");
    let r = send(&n, "u:Zz9!longEnough", "GET", "/_cluster/health", None);
    assert_eq!(r.0, 403, "{r:?}");
    let got = lines(&log, 1);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(
        got[0].contains(r#""audit_category":"MISSING_PRIVILEGES""#),
        "{got:?}"
    );
    assert!(
        got[0].contains(r#""audit_request_effective_user":"u""#),
        "{got:?}"
    );
    assert!(got[0].contains(r#""audit_request_status":403"#), "{got:?}");
}

// docs/specs/security-complete AC-48
#[test]
fn allowed_requests_are_audited_only_when_enabled() {
    let dir = TempDir::new("boot-audit-allowed");
    let (n, log) = boot(&dir, Some("AUTHENTICATED,GRANTED_PRIVILEGES"));
    let r = send(&n, ADMIN, "GET", "/_cluster/health", None);
    assert_eq!(r.0, 200, "{r:?}");
    let got = lines(&log, 2);
    assert_eq!(got.len(), 2, "{got:?}");
    let all = got.join("\n");
    assert!(all.contains("AUTHENTICATED"), "{all}");
    assert!(all.contains("GRANTED_PRIVILEGES"), "{all}");
    // A refused login is not in the enabled set, so it writes nothing more.
    let bad = send(&n, "admin:nope-Password1", "GET", "/_cluster/health", None);
    assert_eq!(bad.0, 401);
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert_eq!(lines(&log, 3).len(), 2);
}

// docs/specs/security-complete AC-50
#[test]
fn audit_config_is_readable_by_administrators_only() {
    let dir = TempDir::new("boot-audit-config");
    let (n, _log) = boot(&dir, None);
    let r = send(&n, ADMIN, "GET", &format!("{API}/audit"), None);
    assert_eq!(r.0, 200, "{r:?}");
    assert!(
        r.1.contains(r#""categories":["FAILED_LOGIN","MISSING_PRIVILEGES"]"#),
        "{r:?}"
    );
    assert!(r.1.contains(r#""sink":"file""#), "{r:?}");
    assert!(r.1.contains(r#""dropped":0"#), "{r:?}");
    send(
        &n,
        ADMIN,
        "PUT",
        &format!("{API}/internalusers/u"),
        Some(r#"{"password":"Zz9!longEnough"}"#),
    );
    let other = send(&n, "u:Zz9!longEnough", "GET", &format!("{API}/audit"), None);
    assert_eq!(other.0, 403, "{other:?}");
    for (method, path) in [("PUT", "/audit/config"), ("PATCH", "/audit")] {
        let r = send(&n, ADMIN, method, &format!("{API}{path}"), Some("{}"));
        assert_eq!(r.0, 403, "{method} {path}: {r:?}");
        assert!(r.1.contains("Access denied"), "{r:?}");
        let other = send(
            &n,
            "u:Zz9!longEnough",
            method,
            &format!("{API}{path}"),
            Some("{}"),
        );
        assert_eq!(other.0, 403, "{method} {path}: {other:?}");
    }
}

// docs/specs/security-complete AC-50
#[test]
fn audit_none_writes_nothing() {
    let dir = TempDir::new("boot-audit-none");
    let (n, log) = boot(&dir, Some("NONE"));
    let bad = send(&n, "admin:nope-Password1", "GET", "/_cluster/health", None);
    assert_eq!(bad.0, 401);
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert!(lines(&log, 1).is_empty());
    let r = send(&n, ADMIN, "GET", &format!("{API}/audit"), None);
    assert!(r.1.contains(r#""enabled":false"#), "{r:?}");
}

#[test]
fn an_unsupported_tenant_is_audited_without_credentials() {
    let dir = TempDir::new("boot-audit-unsupported-tenant");
    let (n, log) = boot(&dir, None);
    let r = support::request_with(
        n.addr(),
        "PUT",
        "/.kibana_1/_doc/1",
        Some(b"{}"),
        Some(ADMIN),
        &[("securitytenant", "private")],
    );
    assert_eq!(r.status, 501, "{}", r.text());
    let got = lines(&log, 1);
    assert_eq!(got.len(), 1, "{got:?}");
    let line: serde_json::Value = serde_json::from_str(&got[0]).expect("json");
    assert_eq!(line["audit_category"], "MISSING_PRIVILEGES");
    assert_eq!(line["audit_request_effective_user"], "admin");
    assert_eq!(line["audit_request_status"], 501);
    assert!(!got[0].contains("Adm1n!Password"), "{got:?}");
    assert!(!got[0].contains("Authorization"), "{got:?}");
}
