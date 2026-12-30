//! The mirror's allow-list over stored security documents; compiled only under `#[cfg(test)]`.

use serde_json::json;

use super::*;

fn stored(kind: &str, inner: &Value) -> Vec<u8> {
    let encoded = base64::engine::general_purpose::STANDARD.encode(inner.to_string());
    json!({ kind: encoded }).to_string().into_bytes()
}

fn meta() -> Value {
    json!({"type": "x", "config_version": 2})
}

#[test]
fn a_user_keeps_its_roles_and_a_bcrypt_hash_only() {
    let doc = stored(
        "internalusers",
        &json!({
            "_meta": meta(),
            "alice": {"hash": "$2y$12$abc", "backend_roles": ["b"], "opendistro_security_roles": ["r"],
                      "attributes": {"team": "x"}, "description": "d", "reserved": true},
            "bob": {"hash": "$3$pbkdf2...", "backend_roles": []},
        }),
    );
    let out = allowed("internalusers", &doc).expect("allowed");
    assert_eq!(
        Value::Object(out),
        json!({
            "alice": {"hash": "$2y$12$abc", "backend_roles": ["b"], "opendistro_security_roles": ["r"],
                      "attributes": {"team": "x"}},
            "bob": {"backend_roles": []},
        })
    );
}

#[test]
fn a_role_keeps_its_permissions_and_the_filters_it_must_refuse() {
    let doc = stored(
        "roles",
        &json!({
            "_meta": meta(),
            "r": {"cluster_permissions": ["c"], "static": false,
                  "index_permissions": [{"index_patterns": ["i*"], "allowed_actions": ["read"],
                                         "dls": "{}", "fls": ["f"], "masked_fields": ["m"], "other": 1}],
                  "tenant_permissions": [{"tenant_patterns": ["t"], "allowed_actions": ["kibana_all_read"], "x": 1}]},
        }),
    );
    let out = allowed("roles", &doc).expect("allowed");
    assert_eq!(
        out["r"],
        json!({"cluster_permissions": ["c"],
               "index_permissions": [{"index_patterns": ["i*"], "allowed_actions": ["read"],
                                      "dls": "{}", "fls": ["f"], "masked_fields": ["m"]}],
               "tenant_permissions": [{"tenant_patterns": ["t"], "allowed_actions": ["kibana_all_read"]}]})
    );
}

#[test]
fn the_config_copies_no_secret() {
    let doc = stored(
        "config",
        &json!({
            "_meta": meta(),
            "config": {"dynamic": {
                "do_not_fail_on_forbidden": false,
                "hosts_resolver_mode": "ip-only",
                "http": {"anonymous_auth_enabled": false, "xff": {"enabled": true, "remoteIpHeader": "x-forwarded-for"}},
                "kibana": {"server_username": "kibanaserver"},
                "authc": {
                    "ldap": {"http_enabled": true, "order": 1, "skip_users": ["svc"],
                             "http_authenticator": {"type": "basic", "challenge": false},
                             "authentication_backend": {"type": "ldap", "config": {"password": "secret"}}},
                    "jwt_hmac": {"http_enabled": true, "order": 2,
                                 "http_authenticator": {"type": "jwt", "config": {"signing_key": "c2VjcmV0", "roles_key": "roles"}}},
                    "jwt_rsa": {"http_enabled": true, "order": 3,
                                "http_authenticator": {"type": "jwt", "config": {"signing_key": "-----BEGIN PUBLIC KEY-----\nAA\n-----END PUBLIC KEY-----",
                                                                                  "required_issuer": "iss-a", "required_audience": "aud-a"}}},
                    "jwt_mixed": {"http_enabled": true, "order": 5,
                                  "http_authenticator": {"type": "jwt", "config": {"signing_key": "-----BEGIN PUBLIC KEY-----\nAA\n-----END PUBLIC KEY-----\n-----BEGIN PRIVATE KEY-----\nNOTPEM\n-----END PRIVATE KEY-----"}}},
                    "oidc": {"http_enabled": true, "order": 4,
                             "http_authenticator": {"type": "openid", "config": {"client_secret": "s"}}},
                },
            }},
        }),
    );
    let out = Value::Object(allowed("config", &doc).expect("allowed")).to_string();
    for secret in [
        "secret",
        "c2VjcmV0",
        "client_secret",
        "kibanaserver",
        "NOTPEM",
    ] {
        assert!(!out.contains(secret), "{secret} copied: {out}");
    }
    assert!(out.contains("BEGIN PUBLIC KEY"), "{out}");
    for kept in [
        "skip_users",
        "svc",
        "required_issuer",
        "aud-a",
        "remoteIpHeader",
        "ip-only",
    ] {
        assert!(out.contains(kept), "{kept} dropped: {out}");
    }
    assert!(
        out.contains(r#""authentication_backend":{"type":"ldap"}"#),
        "{out}"
    );
}

#[test]
fn a_document_that_is_not_one_refuses_the_read() {
    let v1 = stored(
        "roles",
        &json!({"_meta": {"type": "roles", "config_version": 1}}),
    );
    assert_eq!(allowed("roles", &v1), Err(Refused::Version));
    let no_meta = stored("roles", &json!({"r": {}}));
    assert_eq!(allowed("roles", &no_meta), Err(Refused::Version));
    for bad in [
        b"nope".to_vec(),
        json!({"roles": 1}).to_string().into_bytes(),
        json!({"other": "e30="}).to_string().into_bytes(),
        json!({"roles": "!!"}).to_string().into_bytes(),
        json!({"roles": "WzFd"}).to_string().into_bytes(),
    ] {
        assert!(matches!(allowed("roles", &bad), Err(Refused::Shape(_))));
    }
    assert!(Refused::Version.to_string().contains("config_version"));
}

#[test]
fn the_other_kinds_keep_only_what_the_evaluator_reads() {
    let doc = |kind: &str, entry: Value| {
        let out =
            allowed(kind, &stored(kind, &json!({"_meta": meta(), "e": entry}))).expect("allowed");
        out["e"].clone()
    };
    assert_eq!(
        doc(
            "rolesmapping",
            json!({"users": ["u"], "hosts": ["h"], "description": "d"})
        ),
        json!({"users": ["u"], "hosts": ["h"]})
    );
    assert_eq!(
        doc(
            "actiongroups",
            json!({"allowed_actions": ["a"], "reserved": true})
        ),
        json!({"allowed_actions": ["a"]})
    );
    assert_eq!(doc("tenants", json!({"description": "d"})), json!({}));
    assert_eq!(
        doc("nodesdn", json!({"nodes_dn": ["CN=x"]})),
        json!({"nodes_dn": ["CN=x"]})
    );
    assert_eq!(
        doc("allowlist", json!({"enabled": true, "requests": {}})),
        json!({"enabled": true, "requests": {}})
    );
    assert!(
        allowed(
            "audit",
            &stored("audit", &json!({"_meta": meta(), "e": {}}))
        )
        .expect("read")
        .is_empty()
    );
}
