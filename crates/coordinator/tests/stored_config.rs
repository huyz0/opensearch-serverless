//! The stored `securityconfig` (docs/specs/security-parity/SPEC.md, slice 8).

use oss_coordinator::security::{DomainKind, StoredConfig};
use oss_doc::mapping::json::{Json, parse};

const BASIC: &str = r#"{"authentication_backend":{"type":"intern"},"http_authenticator":{"type":"basic","challenge":true},"http_enabled":true,"order":4}"#;
const JWT: &str = r#"{"authentication_backend":{"type":"noop"},"http_authenticator":{"type":"jwt","challenge":false},"http_enabled":true,"order":1}"#;

fn body(authc: &str) -> String {
    format!(r#"{{"dynamic":{{"authc":{{{authc}}}}}}}"#)
}

// docs/specs/security-parity AC-2
#[test]
fn nothing_stored_leaves_every_domain_on() {
    let none = StoredConfig::default();
    for kind in [
        DomainKind::Basic,
        DomainKind::Ldap,
        DomainKind::Jwt,
        DomainKind::Openid,
    ] {
        assert!(none.allows(kind, Some("anyone")));
    }
    assert!(!none.is_stored());
}

// docs/specs/security-parity AC-3
#[test]
fn a_stored_authc_turns_on_only_the_kinds_it_lists_enabled() {
    let cfg = StoredConfig::from_body(
        body(&format!(r#""basic_internal_auth_domain":{BASIC}"#)).as_bytes(),
    )
    .expect("valid");
    assert!(cfg.allows(DomainKind::Basic, Some("u")));
    assert!(!cfg.allows(DomainKind::Jwt, None), "unlisted is off");
    let off = body(&format!(
        r#""b":{},"j":{}"#,
        BASIC.replace(r#""http_enabled":true"#, r#""http_enabled":false"#),
        JWT
    ));
    let cfg = StoredConfig::from_body(off.as_bytes()).expect("valid");
    assert!(!cfg.allows(DomainKind::Basic, Some("u")));
    assert!(cfg.allows(DomainKind::Jwt, None));
}

// docs/specs/security-parity AC-3
#[test]
fn skip_users_are_never_authenticated_by_the_domain() {
    let skip = BASIC.replace(r#""order":4"#, r#""order":4,"skip_users":["svc","b*"]"#);
    let cfg = StoredConfig::from_body(body(&format!(r#""b":{skip}"#)).as_bytes()).expect("ok");
    assert!(!cfg.allows(DomainKind::Basic, Some("svc")));
    assert!(cfg.allows(DomainKind::Basic, Some("other")));
}

// docs/specs/security-parity AC-4
#[test]
fn what_the_plugin_would_refuse_is_refused() {
    for (text, why) in [
        ("not json", "Wrong request body"),
        (r#"{"x":1}"#, "Missing field [dynamic]"),
        (r#"{"dynamic":{"bogus":1}}"#, "Unrecognized field [bogus]"),
        (
            r#"{"dynamic":{"multi_rolespan_enabled":"yes"}}"#,
            "not a boolean",
        ),
        (
            r#"{"dynamic":{"filtered_alias_mode":"loud"}}"#,
            "disallow, warn or nowarn",
        ),
        (
            r#"{"dynamic":{"authc":{"k":{"http_authenticator":{"type":"spnego"}}}}}"#,
            "does not provide",
        ),
        (
            r#"{"dynamic":{"authc":{"k":{"http_authenticator":{"type":"kerberos","config":{"krb_debug":"yes"}}}}}}"#,
            "is not served",
        ),
        (
            r#"{"dynamic":{"authc":{"k":{"http_authenticator":{"type":"kerberos","config":{"acceptor_keytab_filepath":"k"}}}}}}"#,
            "OSS_SECURITY_KERBEROS_KEYTAB",
        ),
        (
            r#"{"dynamic":{"authc":{"k":{"http_authenticator":{"type":"basic"},"order":-1}}}}"#,
            "0 to 10000",
        ),
    ] {
        let refused = StoredConfig::from_body(text.as_bytes()).expect_err(text);
        assert_eq!(refused.status, 400, "{text}");
        assert!(refused.body.contains(why), "{text}: {}", refused.body);
    }
}

// docs/specs/security-parity AC-7
#[test]
fn a_stored_document_that_does_not_check_serves_the_defaults() {
    let cfg = StoredConfig::from_stored(br#"{"dynamic":{"bogus":1}}"#);
    assert!(!cfg.is_stored());
    assert!(cfg.allows(DomainKind::Basic, Some("u")));
}

// docs/specs/security-parity AC-5
#[test]
fn the_answer_is_what_is_enforced() {
    let base = format!(
        r#"{{"config":{{"dynamic":{{"authc":{{"basic_internal_auth_domain":{BASIC},"jwt_auth_domain":{JWT}}},"multi_rolespan_enabled":true}}}}}}"#
    );
    let off = JWT.replace(r#""http_enabled":true"#, r#""http_enabled":false"#);
    let cfg = StoredConfig::from_body(
        format!(r#"{{"dynamic":{{"authc":{{"mine":{off}}},"multi_rolespan_enabled":false}}}}"#)
            .as_bytes(),
    )
    .expect("valid");
    let got = parse(cfg.overlay(&base).as_bytes()).expect("json");
    let dynamic = got
        .get("config")
        .and_then(|c| c.get("dynamic"))
        .expect("dynamic");
    assert_eq!(
        dynamic.get("multi_rolespan_enabled"),
        Some(&Json::Bool(false))
    );
    let authc = dynamic.get("authc").expect("authc");
    assert_eq!(
        authc.get("mine").and_then(|d| d.get("http_enabled")),
        Some(&Json::Bool(false)),
        "the stored jwt domain overlays the node's, under its stored name"
    );
    assert_eq!(
        authc
            .get("basic_internal_auth_domain")
            .and_then(|d| d.get("http_enabled")),
        Some(&Json::Bool(false)),
        "a domain the node has and the document omits is off"
    );
    assert!(authc.get("jwt_auth_domain").is_none());
    // Nothing stored: the base, untouched.
    assert_eq!(StoredConfig::default().overlay(&base), base);
}

#[test]
fn the_stored_text_round_trips() {
    let text = body(&format!(r#""b":{BASIC}"#));
    let cfg = StoredConfig::from_body(text.as_bytes()).expect("ok");
    let stored = cfg.to_stored().expect("stored");
    assert_eq!(StoredConfig::from_stored(stored.as_bytes()), cfg);
    assert!(cfg.flag("multi_rolespan_enabled", true));
}

// docs/specs/security-parity AC-57
#[test]
fn a_stored_saml_domain_is_read_and_skips_its_users() {
    let saml = r#"{"authentication_backend":{"type":"noop"},"http_authenticator":{"type":"saml","challenge":true},"http_enabled":true,"order":5,"skip_users":["svc"]}"#;
    let cfg = StoredConfig::from_body(body(&format!(r#""saml_auth_domain":{saml}"#)).as_bytes())
        .expect("valid");
    assert!(cfg.allows(DomainKind::Saml, Some("alice")));
    assert!(!cfg.allows(DomainKind::Saml, Some("svc")));
    assert!(
        !cfg.allows(DomainKind::Jwt, Some("alice")),
        "only saml is listed"
    );
    let basic_only =
        StoredConfig::from_body(body(&format!(r#""b":{BASIC}"#)).as_bytes()).expect("valid");
    assert!(!basic_only.allows(DomainKind::Saml, Some("alice")));
    let empty = r#"{"http_authenticator":{"type":"saml","config":{}}}"#;
    assert!(
        StoredConfig::from_body(body(&format!(r#""s":{empty}"#)).as_bytes()).is_ok(),
        "an empty config is no config"
    );
    let configured = r#"{"http_authenticator":{"type":"saml","config":{"idp":{"metadata_url":"https://idp/md"}}}}"#;
    let refused = StoredConfig::from_body(body(&format!(r#""s":{configured}"#)).as_bytes())
        .expect_err("a saml config is refused, not ignored");
    assert_eq!(refused.status, 400);
    assert!(
        refused.body.contains("plugins.security.saml.*"),
        "{}",
        refused.body
    );
}

// docs/specs/security-parity AC-85
#[test]
fn a_kerberos_domain_is_stored_with_its_realm_rule() {
    let cfg = StoredConfig::from_body(
        br#"{"dynamic":{"authc":{"k":{"http_authenticator":{"type":"kerberos","challenge":true,
            "config":{"strip_realm_from_principal":false,"krb_debug":true}},"order":2}}}}"#,
    )
    .expect("stores");
    let k = cfg.kerberos().expect("a kerberos domain");
    assert!(!k.strip_realm && k.challenge);
    let plain = StoredConfig::from_body(
        br#"{"dynamic":{"authc":{"k":{"http_authenticator":{"type":"kerberos"}}}}}"#,
    )
    .expect("stores");
    assert!(
        plain.kerberos().expect("domain").strip_realm,
        "stock's default"
    );
    let off = StoredConfig::from_body(
        br#"{"dynamic":{"authc":{"k":{"http_enabled":false,"http_authenticator":{"type":"kerberos"}}}}}"#,
    )
    .expect("stores");
    assert!(off.kerberos().is_none());
}
