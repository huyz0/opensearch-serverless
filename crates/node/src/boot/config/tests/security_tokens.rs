//! The JWT domain's several keys, optional `exp`, and the header and URL parameter a token
//! is read from (docs/specs/security-parity, slice 10, ADR 0141).

use super::*;
use crate::security_setting::Keys;

const TOKENS: &str = include_str!("../../../../../../fixtures/security-jwt/tokens.json");
const SECRET: &str = "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";
const SECRET_2: &str = "ZmVkY2JhOTg3NjU0MzIxMGZlZGNiYTk4NzY1NDMyMTA=";

fn pems() -> (String, String) {
    let t: serde_json::Value = serde_json::from_str(TOKENS).expect("tokens.json");
    let text = |k: &str| t[k].as_str().expect("pem").to_owned();
    (text("rsa_public"), text("p256_public"))
}

fn read(set: &[(&str, &str)]) -> Result<NodeConfig, String> {
    NodeConfig::from_lookup(lookup(&with(set))).map_err(|e| e.to_string())
}

fn keys(set: &[(&str, &str)]) -> usize {
    match read(set)
        .expect("valid")
        .security_jwt
        .expect("a domain")
        .keys
    {
        Keys::Fixed(_) => 1,
        Keys::Several(keys) => keys.len(),
        Keys::Discovered(_) => 0,
    }
}

// AC-24
#[test]
fn several_secrets_and_public_keys_make_one_domain_of_up_to_eight() {
    let (rsa, p256) = pems();
    let two_pems = format!("{rsa}\n{p256}");
    let secrets = format!("{SECRET},{SECRET_2}");
    assert_eq!(keys(&[("OSS_SECURITY_JWT_KEY", SECRET)]), 1);
    assert_eq!(keys(&[("OSS_SECURITY_JWT_KEY", &secrets)]), 2);
    assert_eq!(keys(&[("OSS_SECURITY_JWT_PUBLIC_KEY", &two_pems)]), 2);
    assert_eq!(
        keys(&[
            ("OSS_SECURITY_JWT_KEY", &secrets),
            ("OSS_SECURITY_JWT_PUBLIC_KEY", &two_pems),
        ]),
        4
    );
    let nine = [SECRET; 9].join(",");
    let half_bad = format!("{rsa}\n-----BEGIN PUBLIC KEY-----\nAAAA\n-----END PUBLIC KEY-----\n");
    let with_bad_secret = format!("{SECRET},c2hvcnQ=");
    for bad in [
        [("OSS_SECURITY_JWT_KEY", nine.as_str())],
        [("OSS_SECURITY_JWT_PUBLIC_KEY", half_bad.as_str())],
        [("OSS_SECURITY_JWT_KEY", with_bad_secret.as_str())],
        [("OSS_SECURITY_JWT_KEY", " , ")],
    ] {
        assert!(read(&bad).is_err(), "{bad:?}");
    }
}

// AC-25
#[test]
fn exp_is_required_unless_turned_off_and_off_refuses_what_relies_on_it() {
    let rules = |set: &[(&str, &str)]| read(set).expect("valid").security_jwt.expect("on").rules;
    assert!(rules(&[("OSS_SECURITY_JWT_KEY", SECRET)]).require_exp);
    let off = rules(&[
        ("OSS_SECURITY_JWT_KEY", SECRET),
        ("OSS_SECURITY_JWT_REQUIRE_EXP", "false"),
    ]);
    assert!(!off.require_exp);
    for (extra, value) in [
        ("OSS_SECURITY_JWT_REQUIRE_EXP", "no"),
        ("OSS_SECURITY_JWT_MAX_LIFETIME_SECONDS", "600"),
        ("OSS_SECURITY_JWT_URL_PARAMETER", "access_token"),
    ] {
        let mut set = vec![
            ("OSS_SECURITY_JWT_KEY", SECRET),
            ("OSS_SECURITY_JWT_REQUIRE_EXP", "false"),
        ];
        set.retain(|(k, _)| *k != extra);
        set.push((extra, value));
        assert!(read(&set).is_err(), "{extra}={value}");
    }
    let oidc = [
        (
            "OSS_SECURITY_OIDC_URL",
            "https://idp.example/.well-known/openid-configuration",
        ),
        ("OSS_SECURITY_JWT_REQUIRE_EXP", "false"),
    ];
    assert!(
        read(&oidc).is_err(),
        "exp stays required for a provider's tokens"
    );
}

// AC-26
#[test]
fn the_token_header_and_parameter_are_read_lowercased_and_named_safely() {
    let front = |set: &[(&str, &str)]| read(set).expect("valid").security_front;
    let f = front(&[
        ("OSS_SECURITY_JWT_KEY", SECRET),
        ("OSS_SECURITY_JWT_HEADER", "X-Auth-Token"),
        ("OSS_SECURITY_JWT_URL_PARAMETER", "access_token"),
    ]);
    assert_eq!(f.jwt_header.as_deref(), Some("x-auth-token"));
    assert_eq!(f.jwt_url_parameter.as_deref(), Some("access_token"));
    let plain = front(&[("OSS_SECURITY_JWT_HEADER", "Authorization")]);
    assert_eq!(plain.jwt_header, None, "Authorization is the default");
    for (key, value) in [
        ("OSS_SECURITY_JWT_HEADER", "cookie"),
        ("OSS_SECURITY_JWT_HEADER", "content-length"),
        ("OSS_SECURITY_JWT_HEADER", "x-forwarded-for"),
        ("OSS_SECURITY_JWT_HEADER", "bad header"),
        ("OSS_SECURITY_JWT_URL_PARAMETER", "a&b"),
        ("OSS_SECURITY_JWT_URL_PARAMETER", "a=b"),
    ] {
        assert!(read(&[(key, value)]).is_err(), "{key}={value}");
    }
}
