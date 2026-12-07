//! docs/specs/security-parity slice 16 on a booted node with edge TLS: the certificate APIs show
//! the certificates the edge loaded, only to a caller whose role grants the action once the
//! cluster setting allows it (docs/adr/0145).
#![cfg(all(
    feature = "edge",
    feature = "reader",
    feature = "writer",
    feature = "coordinator"
))]

use oss_node::boot::Node;
use oss_testkit::TempDir;

use crate::boot_security_cert::{boot, pki};
use crate::support;

const ADMIN: &str = "admin:Adm1n!Password";
const READER: &str = "cr:Zz9!longEnough";
const PLAIN: &str = "plain:Zz9!longEnough";
const API: &str = "/_plugins/_security/api";

fn call(n: &Node, who: &str, method: &str, target: &str, body: Option<&str>) -> support::Reply {
    support::request_as(n.addr(), method, target, body.map(str::as_bytes), Some(who))
}

fn json(r: &support::Reply) -> serde_json::Value {
    serde_json::from_str(&r.text()).expect("json")
}

fn setup(n: &Node) {
    for (path, body) in [
        (
            "roles/certs_reader",
            r#"{"cluster_permissions":["restapi:admin/ssl/certs/info"]}"#,
        ),
        ("internalusers/cr", r#"{"password":"Zz9!longEnough"}"#),
        ("internalusers/plain", r#"{"password":"Zz9!longEnough"}"#),
        ("rolesmapping/certs_reader", r#"{"users":["cr"]}"#),
    ] {
        let r = call(n, ADMIN, "PUT", &format!("{API}/{path}"), Some(body));
        assert!(r.status == 200 || r.status == 201, "{path}: {}", r.text());
    }
}

// docs/specs/security-parity AC-65
#[test]
fn the_certificate_apis_stay_closed_until_the_setting_and_a_role_allow_them() {
    let dir = TempDir::new("certs-api");
    let n = boot(&dir, &pki(&dir));
    setup(&n);
    let denied = r#"{"status":"FORBIDDEN","message":"Access denied"}"#;
    for path in ["certificates", "certificates/n1", "ssl/certs"] {
        let r = call(&n, ADMIN, "GET", &format!("{API}/{path}"), None);
        assert_eq!((r.status, r.text().as_str()), (403, denied), "{path}");
        let r = call(&n, READER, "GET", &format!("{API}/{path}"), None);
        assert_eq!(r.status, 403, "{path}");
        assert!(
            r.text().contains("No permission to access REST API"),
            "{path}: {}",
            r.text()
        );
    }
    let on = call(
        &n,
        ADMIN,
        "PUT",
        "/_cluster/settings",
        Some(r#"{"persistent":{"plugins.security.restapi.admin.enabled":true}}"#),
    );
    assert_eq!(on.status, 200, "{}", on.text());
    for path in ["certificates", "certificates/n1", "ssl/certs"] {
        let plain = call(&n, PLAIN, "GET", &format!("{API}/{path}"), None);
        assert_eq!(plain.status, 403, "{path}: {}", plain.text());
        assert!(
            plain.text().contains("No permission to access REST API"),
            "{}",
            plain.text()
        );
        let nobody = support::request_as(n.addr(), "GET", &format!("{API}/{path}"), None, None);
        assert_eq!(nobody.status, 401, "{path}: no credentials");
        let listed = call(&n, READER, "GET", &format!("{API}/{path}"), None);
        assert_eq!(listed.status, 200, "{path}: {}", listed.text());
        let admin = call(&n, ADMIN, "GET", &format!("{API}/{path}"), None);
        assert_eq!(
            admin.status,
            200,
            "all_access grants every cluster action: {}",
            admin.text()
        );
    }
    let off = call(
        &n,
        ADMIN,
        "PUT",
        "/_cluster/settings",
        Some(r#"{"persistent":{"plugins.security.restapi.admin.enabled":false}}"#),
    );
    assert_eq!(off.status, 200, "{}", off.text());
    let closed = call(&n, READER, "GET", &format!("{API}/certificates"), None);
    assert_eq!(closed.status, 403, "switched off again: {}", closed.text());
}

// docs/specs/security-parity AC-63
#[test]
fn every_node_lists_the_certificates_its_edge_loaded() {
    let dir = TempDir::new("certs-list");
    let n = boot(&dir, &pki(&dir));
    setup(&n);
    let on = call(
        &n,
        ADMIN,
        "PUT",
        "/_cluster/settings",
        Some(r#"{"persistent":{"plugins.security.restapi.admin.enabled":true}}"#),
    );
    assert_eq!(on.status, 200, "{}", on.text());
    let all = call(&n, READER, "GET", &format!("{API}/certificates"), None);
    let v = json(&all);
    assert_eq!(v["_nodes"]["total"], 1, "{v}");
    assert_eq!(v["_nodes"]["failed"], 0, "{v}");
    let certs = &v["nodes"]["n1"]["certificates"];
    let http = certs["http"].as_array().expect("http");
    assert_eq!(http.len(), 2, "the client CA, then the server's: {v}");
    assert_eq!(http[0]["has_private_key"], false);
    assert_eq!(http[1]["has_private_key"], true);
    assert_eq!(http[1]["subject_dn"], "CN=rcgen self signed cert");
    assert_eq!(http[1]["san"], "[[2, localhost]]");
    assert_eq!(http[1]["format"], "pem");
    assert!(http[1]["alias"].is_null());
    assert_eq!(certs["transport"], serde_json::json!([]));
    assert_eq!(certs["transport_client"], serde_json::json!([]));
    let one = json(&call(
        &n,
        READER,
        "GET",
        &format!("{API}/certificates/_local?cert_type=http&timeout=5s"),
        None,
    ));
    let keys: Vec<&String> = one["nodes"]["n1"]["certificates"]
        .as_object()
        .expect("object")
        .keys()
        .collect();
    assert_eq!(keys, ["http"], "{one}");
    let bad = call(
        &n,
        READER,
        "GET",
        &format!("{API}/certificates?cert_type=HTTP"),
        None,
    );
    assert_eq!(bad.status, 500, "{}", bad.text());
    assert!(
        bad.text().contains("wrong certificate type HTTP"),
        "{}",
        bad.text()
    );
    let ssl = call(&n, READER, "GET", &format!("{API}/ssl/certs"), None);
    assert_eq!(ssl.status, 200, "{}", ssl.text());
    assert_eq!(
        ssl.header("warning"),
        Some(
            "299 - \"[/ssl/certs] is a deprecated endpoint. Please use [/certificates] instead.\""
        )
    );
    let s = json(&ssl);
    assert_eq!(
        s["http_certificates_list"].as_array().map(Vec::len),
        Some(1),
        "{s}"
    );
    assert!(s["transport_certificates_list"].is_null(), "{s}");
    let legacy = call(
        &n,
        READER,
        "GET",
        "/_opendistro/_security/api/ssl/certs",
        None,
    );
    assert_eq!(legacy.status, 200, "{}", legacy.text());
    assert_eq!(json(&legacy), s);
}
