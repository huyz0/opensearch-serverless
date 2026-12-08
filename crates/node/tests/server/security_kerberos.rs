//! Kerberos sign-in served through the guard with tokens Java's JGSS made
//! (fixtures/kerberos, docs/adr/0192).

use crate::security_stored_config::{ADMIN, call, rig_kerberos, settings};
use crate::support;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use oss_node::security_kerberos::{Acceptor, keytab};
use oss_node::security_runtime::{KERBEROS_PRINCIPALS, KERBEROS_SKEW};
use serde_json::Value;

#[allow(clippy::disallowed_methods, reason = "a test reads its fixture whole")]
fn fixture() -> Value {
    let path = format!(
        "{}/../../fixtures/kerberos/aes256.json",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(path).expect("fixture")).expect("json")
}

fn token(f: &Value, kind: &str) -> String {
    format!(
        "raw:Negotiate {}",
        f[kind]["token"].as_str().expect("token")
    )
}

fn rig(f: &Value) -> crate::security_stored_config::Rig {
    let keys = STANDARD
        .decode(f["keytab"].as_str().expect("keytab"))
        .expect("b64");
    let acceptor = Acceptor::new(keytab::parse(&keys).expect("keytab"));
    rig_kerberos(acceptor, f["recorded_ms"].as_u64().expect("ms"))
}

fn json(text: &str) -> Value {
    serde_json::from_str(text).expect("json")
}

// docs/specs/security-parity AC-85
#[test]
fn a_jgss_ticket_signs_in_its_principal_once_the_acceptor_principal_is_set() {
    let f = fixture();
    let r = rig(&f);
    let spnego = token(&f, "spnego");
    // No acceptor principal set: no Kerberos sign-in.
    assert_eq!(call(&r, &spnego, "GET", "/account", None).0, 401);
    r.runtime.apply(&settings(&[
        (KERBEROS_PRINCIPALS, "HTTP/node.example.com"),
        (KERBEROS_SKEW, "5m"),
    ]));
    let who = call(&r, &spnego, "GET", "/account", None);
    assert_eq!(who.0, 200, "{}", who.1);
    let who = json(&who.1);
    assert_eq!(who["user_name"], "alice/admin");
    assert_eq!(
        who["backend_roles"],
        serde_json::json!(["kerberos:alice/admin"])
    );
    // The same authenticator twice is a replay.
    assert_eq!(call(&r, &spnego, "GET", "/account", None).0, 401);
    // Another principal list leaves this ticket out.
    r.runtime.apply(&settings(&[(
        KERBEROS_PRINCIPALS,
        "HTTP/other.example.com",
    )]));
    assert_eq!(
        call(&r, &token(&f, "spnego_mutual"), "GET", "/account", None).0,
        401
    );
}

// docs/specs/security-parity AC-85
#[test]
fn a_stored_kerberos_domain_challenges_with_negotiate_and_keeps_the_realm_when_asked() {
    let f = fixture();
    let r = rig(&f);
    r.runtime.apply(&settings(&[
        (KERBEROS_PRINCIPALS, "HTTP/node.example.com"),
        (
            "plugins.security.restapi.allow_securityconfig_modification",
            "true",
        ),
    ]));
    let domain = r#"{"dynamic":{"authc":{
        "basic":{"order":0,"http_enabled":true,"http_authenticator":{"type":"basic","challenge":false},"authentication_backend":{"type":"intern"}},
        "krb":{"order":1,"http_enabled":true,"http_authenticator":{"type":"kerberos","challenge":true,"config":{"strip_realm_from_principal":false,"krb_debug":false}}}}}}"#;
    let put = call(&r, ADMIN, "PUT", "/securityconfig/config", Some(domain));
    assert_eq!(put.0, 200, "{}", put.1);
    r.now.fetch_add(
        crate::security_stored_config::INTERVAL + 1,
        std::sync::atomic::Ordering::SeqCst,
    );
    let bare = support::request_as(
        r.server.local_addr(),
        "GET",
        "/_plugins/_security/api/account",
        None,
        None,
    );
    assert_eq!(bare.status, 401);
    assert_eq!(bare.header("www-authenticate"), Some("Negotiate"));
    assert_eq!(
        json(&bare.text()),
        serde_json::json!({"error":{"header":{"WWW-Authenticate":"Negotiate"}}})
    );
    let who = call(&r, &token(&f, "krb5"), "GET", "/account", None);
    assert_eq!(who.0, 200, "{}", who.1);
    assert_eq!(json(&who.1)["user_name"], "alice/admin@EXAMPLE.COM");
    // Basic still signs in beside it.
    assert_eq!(call(&r, ADMIN, "GET", "/account", None).0, 200);
    // A challenging domain earlier in order sends its own challenge, as stock does.
    let basic_first = domain.replace(r#""challenge":false"#, r#""challenge":true"#);
    let put = call(
        &r,
        ADMIN,
        "PUT",
        "/securityconfig/config",
        Some(&basic_first),
    );
    assert_eq!(put.0, 200, "{}", put.1);
    r.now.fetch_add(
        crate::security_stored_config::INTERVAL + 1,
        std::sync::atomic::Ordering::SeqCst,
    );
    let bare = support::request_as(
        r.server.local_addr(),
        "GET",
        "/_plugins/_security/api/account",
        None,
        None,
    );
    assert_eq!(bare.status, 401);
    assert!(
        bare.header("www-authenticate")
            .is_some_and(|c| c.starts_with("Basic")),
        "{:?}",
        bare.headers
    );
}
