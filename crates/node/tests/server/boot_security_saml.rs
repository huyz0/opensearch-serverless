//! SAML on a booted node, configured by its variables (docs/adr/0146): the 401 names the IdP,
//! Dashboards learns the SAML option, and a fresh signed response is exchanged for a token that
//! signs in.
#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;

use crate::security_saml::test_idp::{BASE, IDP, Idp, REQUEST, SP};
use crate::support;

fn boot(dir: &TempDir, metadata: &str) -> Node {
    let root = dir.path().join("store").to_string_lossy().into_owned();
    let hash = bcrypt::hash("Adm1n!Password", 4).expect("hashes");
    let metadata = metadata.to_owned();
    let lookup = |key: &str| match key {
        "OSS_SECURITY_ADMIN_USER" => Some("admin".to_owned()),
        "OSS_SECURITY_ADMIN_HASH" => Some(hash.clone()),
        "OSS_SECURITY_SAML_METADATA_CONTENT" => Some(metadata.clone()),
        "OSS_SECURITY_SAML_IDP_ENTITY_ID" => Some(IDP.to_owned()),
        "OSS_SECURITY_SAML_SP_ENTITY_ID" => Some(SP.to_owned()),
        "OSS_SECURITY_SAML_DASHBOARDS_URL" => Some("https://dash.example.com".to_owned()),
        "OSS_SECURITY_SAML_EXCHANGE_KEY" => {
            Some("dGhlIHNhbWwgZXhjaGFuZ2Uga2V5IG9mIHRoaXMgdGVzdCBpZHA".to_owned())
        }
        "OSS_SECURITY_SAML_ROLES_KEY" => Some("roles".to_owned()),
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".to_owned()),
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

#[test]
fn a_booted_node_signs_in_a_saml_user() {
    let dir = TempDir::new("boot-saml");
    let idp = Idp::new();
    let n = boot(&dir, &idp.metadata("https://idp.example.com/sso", None));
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
}
