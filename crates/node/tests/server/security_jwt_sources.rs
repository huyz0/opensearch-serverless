//! Where a token is read from and what checks it (docs/specs/security-parity, slice 10,
//! ADR 0141): a custom header, a URL parameter taken out before routing, several keys, and
//! `exp` made optional. Tokens are the PyJWT-minted ones of `fixtures/security-jwt`.

use crate::security_jwt::tokens;
use crate::security_proxy_rig::{AUTHINFO, Rig, Via, basic, json, rig_jwt, send};

use oss_coordinator::security::Rules;
use oss_node::security_jwt::Key;
use oss_node::security_setting::{FrontSettings, JwtSettings, Keys};
use serde_json::Value;

const ADMIN: &str = "admin:Adm1n!Password";

fn token(group: &str, name: &str) -> String {
    tokens()[group][name].as_str().expect("token").to_owned()
}

fn settings(keys: Keys, require_exp: bool) -> JwtSettings {
    JwtSettings {
        keys,
        rules: Rules {
            roles_key: Some("roles".to_owned()),
            issuer: Some("issuer-a".to_owned()),
            audience: Some("aud-a".to_owned()),
            require_exp,
            ..Rules::default()
        },
    }
}

fn secret() -> Key {
    Key::secret(tokens()["hs_secret"].as_str().expect("secret")).expect("key")
}

fn front(header: Option<&str>, parameter: Option<&str>, anonymous: bool) -> FrontSettings {
    FrontSettings {
        anonymous,
        jwt_header: header.map(str::to_owned),
        jwt_url_parameter: parameter.map(str::to_owned),
        ..FrontSettings::default()
    }
}

fn user(r: &Rig, target: &str, headers: &[(&str, &str)]) -> (u16, Value) {
    let (status, body) = send(r, Via::Plain, target, headers);
    let v = if status == 200 {
        json(&body)
    } else {
        Value::Null
    };
    (status, v["user_name"].clone())
}

// AC-27
#[test]
fn a_custom_header_carries_the_token_and_authorization_stays_basic() {
    let r = rig_jwt(
        &front(Some("x-auth-token"), None, false),
        &settings(Keys::Fixed(secret()), true),
    );
    let hs = token("valid", "HS256");
    let bearer = format!("Bearer {hs}");
    let admin = basic(ADMIN);
    assert_eq!(
        user(&r, AUTHINFO, &[("x-auth-token", &hs)]),
        (200, "jwt-user".into())
    );
    assert_eq!(
        user(&r, AUTHINFO, &[("x-auth-token", &bearer)]),
        (200, "jwt-user".into())
    );
    assert_eq!(
        user(&r, AUTHINFO, &[("authorization", &admin)]),
        (200, "admin".into())
    );
    let tampered = token("invalid", "tampered");
    for headers in [
        vec![("x-auth-token", admin.as_str())],
        vec![
            ("x-auth-token", tampered.as_str()),
            ("authorization", admin.as_str()),
        ],
        vec![("authorization", bearer.as_str())],
        vec![("x-auth-token", hs.as_str()), ("x-auth-token", hs.as_str())],
        vec![("x-auth-token", "")],
    ] {
        assert_eq!(user(&r, AUTHINFO, &headers).0, 401, "{headers:?}");
    }
}

// AC-28
#[test]
fn a_url_parameter_carries_the_token_only_without_a_header_and_no_handler_sees_it() {
    let r = rig_jwt(
        &front(None, Some("access_token"), true),
        &settings(Keys::Fixed(secret()), true),
    );
    let hs = token("valid", "HS256");
    let tampered = token("invalid", "tampered");
    let at = |t: &str| format!("{AUTHINFO}?access_token={t}");
    assert_eq!(user(&r, &at(&hs), &[]), (200, "jwt-user".into()));
    let encoded = format!("{AUTHINFO}?acc%65ss_token={hs}");
    assert_eq!(user(&r, &encoded, &[]), (200, "jwt-user".into()));
    // A header wins: a bad parameter beside it is never read.
    let admin = basic(ADMIN);
    assert_eq!(
        user(&r, &at(&tampered), &[("authorization", &admin)]),
        (200, "admin".into())
    );
    // A sent token that fails, or does not decode, is a failed login, never the anonymous user.
    assert_eq!(user(&r, &at(&tampered), &[]).0, 401);
    assert_eq!(user(&r, &at("%zz"), &[]).0, 401);
    assert_eq!(
        user(&r, AUTHINFO, &[]),
        (200, "opendistro_security_anonymous".into())
    );
    // Taken out before routing: the parameter check passes and the handler never sees it.
    let (status, body) = send(&r, Via::Plain, &format!("/echo?q=1&access_token={hs}"), &[]);
    assert_eq!(status, 200, "{body}");
    assert_eq!(json(&body)[6], "query=q=1");
    // No error body repeats the token: a wrong method names the target without it.
    let wrong = crate::security_proxy_rig::sent(
        r.server.local_addr(),
        Via::Plain,
        "DELETE",
        &format!("/echo?q=1&access_token={hs}"),
        &[],
        "",
    );
    assert_eq!(wrong.0, 405, "{}", wrong.1);
    assert!(wrong.1.contains("[/echo?q=1]"), "{}", wrong.1);
    assert!(!wrong.1.contains(&hs), "{}", wrong.1);
}

// AC-29
#[test]
fn several_keys_each_admit_their_own_tokens_and_no_key_changes_algorithm() {
    let rsa = Key::public(tokens()["rsa_public"].as_str().expect("pem")).expect("key");
    let r = rig_jwt(
        &front(None, None, false),
        &settings(Keys::Several(vec![secret(), rsa]), true),
    );
    for alg in ["HS256", "HS512", "RS256", "RS512"] {
        let bearer = format!("Bearer {}", token("valid", alg));
        assert_eq!(
            user(&r, AUTHINFO, &[("authorization", &bearer)]).0,
            200,
            "{alg}"
        );
    }
    for (group, name) in [
        ("valid", "ES256"),
        ("invalid", "rsa_public_as_hmac_secret"),
        ("invalid", "alg_none"),
        ("invalid", "tampered"),
    ] {
        let bearer = format!("Bearer {}", token(group, name));
        assert_eq!(
            user(&r, AUTHINFO, &[("authorization", &bearer)]).0,
            401,
            "{name}"
        );
    }
}

// AC-25
#[test]
fn a_token_without_exp_is_admitted_only_when_exp_is_optional() {
    let no_exp = format!("Bearer {}", token("invalid", "no_exp"));
    let expired = format!("Bearer {}", token("invalid", "expired"));
    let strict = rig_jwt(
        &front(None, None, false),
        &settings(Keys::Fixed(secret()), true),
    );
    assert_eq!(
        user(&strict, AUTHINFO, &[("authorization", &no_exp)]).0,
        401
    );
    let open = rig_jwt(
        &front(None, None, false),
        &settings(Keys::Fixed(secret()), false),
    );
    assert_eq!(
        user(&open, AUTHINFO, &[("authorization", &no_exp)]),
        (200, "jwt-user".into())
    );
    assert_eq!(user(&open, AUTHINFO, &[("authorization", &expired)]).0, 401);
}
