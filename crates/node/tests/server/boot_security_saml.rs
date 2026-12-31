//! SAML on a booted node, turned on by its persisted `plugins.security.saml.*` settings with the
//! exchange key in the node's environment (docs/adr/0146): only the security administrator may
//! write them, the 401 then names the IdP, Dashboards learns the SAML option, a fresh signed
//! response is exchanged for a token that signs in, and removing the settings turns SAML off.
#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;

use crate::security_saml::test_idp::{BASE, IDP, Idp, REQUEST, SP};
use crate::support;

const ADMIN: &str = "admin:Adm1n!Password";
const SETTINGS: &str = "/_cluster/settings";

fn boot(dir: &TempDir) -> Node {
    let root = dir.path().join("store").to_string_lossy().into_owned();
    let hash = bcrypt::hash("Adm1n!Password", 4).expect("hashes");
    let lookup = |key: &str| match key {
        "OSS_SECURITY_ADMIN_USER" => Some("admin".to_owned()),
        "OSS_SECURITY_ADMIN_HASH" => Some(hash.clone()),
        "OSS_SECURITY_SAML_EXCHANGE_KEY" => {
            Some("dGhlIHNhbWwgZXhjaGFuZ2Uga2V5IG9mIHRoaXMgdGVzdCBpZHA".to_owned())
        }
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some(crate::spare_addr().to_owned()),
        _ => None,
    };
    start(&NodeConfig::from_lookup(lookup).expect("valid")).expect("starts")
}

/// The base response moved to now, so a booted node's wall clock accepts it.
fn current() -> String {
    let now = jiff::Timestamp::now().as_second();
    let at = |offset: i64| {
        jiff::Timestamp::from_second(now.saturating_add(offset))
            .expect("in range")
            .strftime("%Y-%m-%dT%H:%M:%SZ")
            .to_string()
    };
    BASE.replace("2026-12-07T09:55:00Z", &at(-300))
        .replace("2026-12-07T10:05:00Z", &at(300))
        .replace("2026-12-07T10:00:00Z", &at(0))
        .replace("2026-12-07T18:00:00Z", &at(3600))
}

fn call(n: &Node, who: Option<&str>, method: &str, path: &str, body: &str) -> support::Reply {
    support::request_as(n.addr(), method, path, Some(body.as_bytes()), who)
}

fn saml_settings(metadata: &str) -> String {
    serde_json::json!({"persistent": {
        "plugins.security.saml.idp.metadata_content": metadata,
        "plugins.security.saml.idp.entity_id": IDP,
        "plugins.security.saml.sp.entity_id": SP,
        "plugins.security.saml.kibana_url": "https://dash.example.com",
        "plugins.security.saml.roles_key": "roles",
    }})
    .to_string()
}

// docs/specs/security-parity AC-57
#[test]
fn a_booted_node_signs_in_a_saml_user() {
    let dir = TempDir::new("boot-saml");
    let idp = Idp::new();
    let n = boot(&dir);
    let before = support::request_as(n.addr(), "GET", "/_plugins/_security/authinfo", None, None);
    assert_eq!(
        before.header("www-authenticate"),
        Some("Basic realm=\"OpenSearch Security\""),
        "no SAML until its settings are written"
    );
    let set = call(
        &n,
        Some(ADMIN),
        "PUT",
        SETTINGS,
        &saml_settings(&idp.metadata("https://idp.example.com/sso", None)),
    );
    assert_eq!(set.status, 200, "{}", set.text());
    let refused = support::request_as(n.addr(), "GET", "/_plugins/_security/authinfo", None, None);
    assert_eq!(refused.status, 401);
    let challenge = refused.header("www-authenticate").expect("challenge");
    assert!(
        challenge.starts_with("X-Security-IdP realm=\"OpenSearch Security\""),
        "{challenge}"
    );
    let dash = support::request_as(
        n.addr(),
        "GET",
        "/_plugins/_security/dashboardsinfo",
        None,
        Some("admin:Adm1n!Password"),
    );
    assert!(
        dash.text()
            .contains(r#""sign_in_options":["BASIC","SAML"]"#),
        "{}",
        dash.text()
    );
    let body = format!(
        r#"{{"SAMLResponse":"{}","RequestId":"{REQUEST}"}}"#,
        STANDARD.encode(idp.sign(&current(), "_assert1"))
    );
    let reply = support::request_as(
        n.addr(),
        "POST",
        "/_plugins/_security/api/authtoken",
        Some(body.as_bytes()),
        None,
    );
    assert_eq!(reply.status, 200, "{}", reply.text());
    let v: serde_json::Value = serde_json::from_str(&reply.text()).expect("json");
    let token = v["authorization"]
        .as_str()
        .expect("token")
        .trim_start_matches("bearer ");
    let info = support::request_as(
        n.addr(),
        "GET",
        "/_plugins/_security/authinfo",
        None,
        Some(&format!("raw:Bearer {token}")),
    );
    assert_eq!(info.status, 200, "{}", info.text());
    assert!(
        info.text().contains(r#""user_name":"alice@example.com""#),
        "{}",
        info.text()
    );
    assert!(
        info.text().contains(r#""sso_logout_url":null"#),
        "no SLO in this IdP's metadata"
    );
    let off = r#"{"persistent":{"plugins.security.saml.idp.metadata_content":null,"plugins.security.saml.idp.entity_id":null,"plugins.security.saml.sp.entity_id":null,"plugins.security.saml.kibana_url":null,"plugins.security.saml.roles_key":null}}"#;
    let cleared = call(&n, Some(ADMIN), "PUT", SETTINGS, off);
    assert_eq!(cleared.status, 200, "{}", cleared.text());
    let gone = call(&n, None, "POST", "/_plugins/_security/api/authtoken", &body);
    assert_eq!(
        gone.status,
        401,
        "the exchange is closed again: {}",
        gone.text()
    );
    let after = support::request_as(n.addr(), "GET", "/_plugins/_security/authinfo", None, None);
    assert_eq!(
        after.header("www-authenticate"),
        Some("Basic realm=\"OpenSearch Security\"")
    );
}

// docs/specs/security-parity AC-59
#[test]
fn only_the_security_administrator_writes_the_saml_settings() {
    let dir = TempDir::new("boot-saml-admin");
    let n = boot(&dir);
    for (path, body) in [
        (
            "roles/settings_writer",
            r#"{"cluster_permissions":["cluster:admin/settings/update"]}"#,
        ),
        ("internalusers/ops", r#"{"password":"Zz9!longEnough"}"#),
        ("rolesmapping/settings_writer", r#"{"users":["ops"]}"#),
    ] {
        let r = call(
            &n,
            Some(ADMIN),
            "PUT",
            &format!("/_plugins/_security/api/{path}"),
            body,
        );
        assert!(r.status == 200 || r.status == 201, "{path}: {}", r.text());
    }
    let ops = Some("ops:Zz9!longEnough");
    let other = call(
        &n,
        ops,
        "PUT",
        SETTINGS,
        r#"{"persistent":{"serverless.sql.enabled":"true"}}"#,
    );
    assert_eq!(
        other.status,
        200,
        "other settings stay open to the role: {}",
        other.text()
    );
    let idp = r#"{"persistent":{"plugins.security.saml.idp.entity_id":"http://evil"}}"#;
    let refused = call(&n, ops, "PUT", SETTINGS, idp);
    assert_eq!(refused.status, 403, "{}", refused.text());
    assert!(
        refused.text().contains("No permission to access REST API"),
        "{}",
        refused.text()
    );
    let bad = call(
        &n,
        Some(ADMIN),
        "PUT",
        SETTINGS,
        r#"{"persistent":{"plugins.security.saml.idp.metadata_url":"ftp://idp/md"}}"#,
    );
    assert_eq!(bad.status, 400, "{}", bad.text());
    assert!(bad.text().contains("must be https"), "{}", bad.text());
    let partial = call(
        &n,
        Some(ADMIN),
        "PUT",
        SETTINGS,
        r#"{"persistent":{"plugins.security.saml.idp.metadata_url":"https://idp.example.com/md"}}"#,
    );
    assert_eq!(
        partial.status,
        400,
        "the whole set is judged: {}",
        partial.text()
    );
    assert!(
        partial.text().contains("idp.entity_id"),
        "{}",
        partial.text()
    );
    let read = call(&n, Some(ADMIN), "GET", SETTINGS, "");
    assert!(!read.text().contains("evil"), "{}", read.text());
}
