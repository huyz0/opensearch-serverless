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

fn set(n: &Node, key: &str, value: bool) {
    let body = format!(r#"{{"persistent":{{"{key}":{value}}}}}"#);
    let r = call(n, ADMIN, "PUT", "/_cluster/settings", Some(&body));
    assert_eq!(r.status, 200, "{key}: {}", r.text());
}

fn reload(n: &Node, who: &str, cert_type: &str) -> support::Reply {
    call(
        n,
        who,
        "PUT",
        &format!("{API}/ssl/{cert_type}/reloadcerts"),
        None,
    )
}

fn leaf_serial(n: &Node) -> String {
    let v = json(&call(
        n,
        ADMIN,
        "GET",
        &format!("{API}/certificates/_local"),
        None,
    ));
    v["nodes"]["n1"]["certificates"]["http"][1]["serial_number"]
        .as_str()
        .expect("serial")
        .to_owned()
}

fn write_server(pki: &crate::boot_security_cert::Pki, name: &str) {
    let server = rcgen::generate_simple_self_signed(vec![name.to_owned()]).expect("cert");
    std::fs::write(&pki.cert, server.cert.pem()).expect("cert");
    std::fs::write(&pki.key, server.key_pair.serialize_pem()).expect("key");
}

// docs/specs/security-parity AC-66
// docs/specs/security-parity AC-67
#[test]
fn a_reload_serves_new_files_only_when_the_settings_allow_it() {
    let dir = TempDir::new("certs-reload");
    let pki = pki(&dir);
    let n = boot(&dir, &pki);
    setup(&n);
    let r = reload(&n, ADMIN, "http");
    assert_eq!(r.status, 403, "closed by default: {}", r.text());
    set(&n, "plugins.security.restapi.admin.enabled", true);
    let r = reload(&n, READER, "http");
    assert_eq!(r.status, 403, "the info role does not reload: {}", r.text());
    let r = reload(&n, ADMIN, "http");
    assert_eq!(r.status, 400, "{}", r.text());
    assert_eq!(
        json(&r)["message"],
        "no handler found for uri [/_plugins/_security/api/ssl/http/reloadcerts] and method \
         [PUT]. In order to use SSL reload functionality set \
         plugins.security.ssl_cert_reload_enabled to true"
    );
    set(&n, "plugins.security.ssl_cert_reload_enabled", true);
    let first = leaf_serial(&n);
    let r = reload(&n, ADMIN, "HTTP");
    assert_eq!(
        (r.status, r.text().as_str()),
        (200, r#"{"message":"updated http certs"}"#),
        "unchanged files"
    );
    assert_eq!(leaf_serial(&n), first);
    let r = reload(&n, ADMIN, "transport");
    assert_eq!(
        (r.status, r.text().as_str()),
        (
            400,
            r#"{"status":"BAD_REQUEST","message":"SSL for transport is disabled"}"#
        )
    );
    let r = reload(&n, ADMIN, "transport_client");
    assert_eq!(r.status, 403, "{}", r.text());
    assert!(
        r.text().contains("invalid uri path, please use"),
        "{}",
        r.text()
    );
    write_server(&pki, "localhost");
    let r = reload(&n, ADMIN, "http");
    assert_eq!(r.status, 200, "same names: {}", r.text());
    let second = leaf_serial(&n);
    assert_ne!(second, first, "the view follows the reload");
    write_server(&pki, "other.example");
    let r = reload(&n, ADMIN, "http");
    assert_eq!(r.status, 500, "{}", r.text());
    assert!(
        r.text().contains("differ from the loaded ones"),
        "{}",
        r.text()
    );
    assert_eq!(leaf_serial(&n), second, "a refusal keeps the view");
    set(
        &n,
        "plugins.security.ssl.http.enforce_cert_reload_dn_verification",
        false,
    );
    let r = reload(&n, ADMIN, "http");
    assert_eq!(r.status, 200, "names unchecked: {}", r.text());
    assert_ne!(leaf_serial(&n), second);
    let legacy = call(
        &n,
        ADMIN,
        "PUT",
        "/_opendistro/_security/api/ssl/http/reloadcerts",
        None,
    );
    assert_eq!(legacy.status, 200, "{}", legacy.text());
    let outcomes = reload_outcomes(&dir, 6);
    assert_eq!(
        outcomes,
        [
            "unchanged",
            "SSL for transport is disabled",
            "updated",
            "the new certificates' subject DNs, issuer DNs or SANs differ from the loaded ones",
            "updated",
            "unchanged",
        ],
        "every reload past the settings is audited by the route"
    );
}

/// The outcomes of the audited reloads, once `count` are written.
// The test reads its own small audit file whole.
#[allow(clippy::disallowed_methods)]
fn reload_outcomes(dir: &TempDir, count: usize) -> Vec<String> {
    let until = std::time::Instant::now()
        .checked_add(std::time::Duration::from_secs(10))
        .expect("deadline");
    loop {
        let text = std::fs::read_to_string(dir.path().join("audit.log")).unwrap_or_default();
        let lines: Vec<serde_json::Value> = text
            .lines()
            .filter(|l| l.contains("SSL_CERTS_RELOAD"))
            .map(|l| serde_json::from_str(l).expect("json"))
            .collect();
        if lines.len() >= count || std::time::Instant::now() > until {
            for l in &lines {
                assert_eq!(l["audit_request_effective_user"], "admin", "{l}");
                assert_eq!(l["audit_node_id"], "n1", "{l}");
            }
            return lines
                .iter()
                .map(|l| l["outcome"].as_str().expect("outcome").to_owned())
                .collect();
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}
