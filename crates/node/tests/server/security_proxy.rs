//! docs/specs/security-parity slice 3b: the trusted-proxy domain (`proxy`, `extended-proxy`)
//! proven by a listed certificate name or the proxy secret over an edge-vouched connection,
//! and the headers it reads taken out of every request (ADR 0140).

// ARITH: small fixed sizes in a test; no overflow.
#![allow(clippy::arithmetic_side_effects)]

use crate::security_authn::{ADMIN, API};
use crate::security_proxy_rig::*;

use std::sync::atomic::Ordering;

use serde_json::Value;

// AC-18
#[test]
fn a_listed_proxy_names_the_user_roles_attributes_and_client_address() {
    let r = rig(&front(Some("x-proxy-ext-"), false));
    let (status, body) = send(
        &r,
        Via::Edge(Some("nginx")),
        AUTHINFO,
        &[
            ("x-proxy-user", "alice"),
            ("x-proxy-roles", " analysts , ,ops"),
            ("x-proxy-ext-dept", "eng"),
            ("x-forwarded-for", "10.0.0.1, 203.0.113.9"),
            ("x-forwarded-for", "192.0.2.7:4431"),
        ],
    );
    assert_eq!(status, 200, "{body}");
    let v = json(&body);
    assert_eq!(v["user_name"], "alice");
    assert_eq!(v["backend_roles"], serde_json::json!(["analysts", "ops"]));
    assert_eq!(
        v["custom_attribute_names"],
        serde_json::json!(["attr.proxy.dept", "attr.proxy.username"])
    );
    assert_eq!(v["remote_address"], "192.0.2.7:4431", "the rightmost entry");
    // Without X-Forwarded-For the address is the connection's; an entry that does not
    // parse gives none, never the proxy's own.
    let alone = |xff: Option<&str>| {
        let mut headers = vec![("x-proxy-user", "alice")];
        headers.extend(xff.map(|x| ("x-forwarded-for", x)));
        json(&send(&r, Via::Edge(Some("nginx")), AUTHINFO, &headers).1)["remote_address"].clone()
    };
    assert_eq!(alone(None), "198.51.100.4:7000");
    assert_eq!(alone(Some("10.0.0.1, unknown")), Value::Null);
    assert_eq!(alone(Some("2001:db8::5")), "[2001:db8::5]:0");
}

// AC-18
#[test]
fn a_listed_proxy_without_a_user_header_falls_through_and_is_never_its_own_identity() {
    let r = rig(&front(None, false));
    let none = send(&r, Via::Edge(Some("nginx")), AUTHINFO, &[]);
    assert_eq!(none.0, 401, "the proxy's own name is no identity");
    let admin = send(
        &r,
        Via::Edge(Some("nginx")),
        AUTHINFO,
        &[("authorization", &basic(ADMIN))],
    );
    assert_eq!(admin.0, 200, "{admin:?}");
    assert_eq!(json(&admin.1)["user_name"], "admin");
    // An unlisted certificate name is a certificate identity, and its proxy headers are
    // dropped unread.
    let cert = send(
        &r,
        Via::Edge(Some("someone")),
        AUTHINFO,
        &[("x-proxy-user", "alice")],
    );
    assert_eq!(cert.0, 200, "{cert:?}");
    assert_eq!(json(&cert.1)["user_name"], "cert:someone");
}

// AC-19
#[test]
fn the_proxy_secret_proves_a_proxy_only_over_the_edge_and_once() {
    let r = rig(&front(None, false));
    let with = |via: Via<'_>, secrets: &[&str]| {
        let mut headers = vec![("x-proxy-user", "bob")];
        headers.extend(secrets.iter().map(|s| ("x-oss-proxy-secret", *s)));
        send(&r, via, AUTHINFO, &headers)
    };
    let ok = with(Via::Edge(None), &[PROXY_SECRET]);
    assert_eq!(ok.0, 200, "{ok:?}");
    assert_eq!(json(&ok.1)["user_name"], "bob");
    assert_eq!(with(Via::Edge(None), &["wrong"]).0, 401);
    assert_eq!(with(Via::Plain, &[PROXY_SECRET]).0, 401, "not vouched for");
    assert_eq!(
        with(Via::Edge(None), &[PROXY_SECRET, PROXY_SECRET]).0,
        401,
        "repeated"
    );
}

// AC-19
#[test]
fn wrong_proxy_secrets_are_throttled_and_never_lock_out_the_proxy() {
    let r = rig(&front(None, false));
    let addr = r.server.local_addr();
    let wrong = || {
        send_now(
            addr,
            Via::Edge(None),
            AUTHINFO,
            &[("x-oss-proxy-secret", "x")],
        )
    };
    // Senders the edge did not vouch for are refused without filling the bucket.
    for _ in 0..10 {
        assert_eq!(
            send_now(addr, Via::Plain, AUTHINFO, &[("x-oss-proxy-secret", "x")]).0,
            401
        );
    }
    for _ in 0..5 {
        assert_eq!(wrong().0, 401);
    }
    assert_eq!(wrong().0, 429);
    let right = || {
        send_now(
            addr,
            Via::Edge(None),
            AUTHINFO,
            &[
                ("x-oss-proxy-secret", PROXY_SECRET),
                ("x-proxy-user", "bob"),
            ],
        )
    };
    assert_eq!(
        right().0,
        200,
        "the right secret is admitted while the wrong ones wait"
    );
    r.now.fetch_add(11_000, Ordering::SeqCst);
    assert_eq!(wrong().0, 401, "a new window");
}

// AC-19, AC-23
#[test]
fn proxy_logins_and_wrong_secrets_are_audited_with_the_forwarded_address() {
    let dir = oss_testkit::TempDir::new("proxy-audit");
    let file = dir.path().join("audit.log");
    let r = rig_audited(&front(None, false), Some(&file.display().to_string()));
    let ok = send(
        &r,
        Via::Edge(Some("nginx")),
        AUTHINFO,
        &[
            ("x-proxy-user", "dave"),
            ("x-forwarded-for", "192.0.2.9:80"),
        ],
    );
    assert_eq!(ok.0, 200, "{ok:?}");
    assert_eq!(
        send(
            &r,
            Via::Edge(None),
            AUTHINFO,
            &[("x-oss-proxy-secret", "x")]
        )
        .0,
        401
    );
    let text = audited(&file, "wrong proxy secret");
    let login = text
        .lines()
        .find(|l| l.contains("\"dave\""))
        .unwrap_or_default();
    assert!(
        login.contains(r#""audit_request_remote_address":"192.0.2.9""#),
        "{text}"
    );
    assert!(
        login.contains(r#""audit_request_auth_source":"proxy""#),
        "{text}"
    );
    let refused = text
        .lines()
        .find(|l| l.contains("wrong proxy secret"))
        .unwrap_or_default();
    assert!(refused.contains("FAILED_LOGIN"), "{text}");
    assert!(
        refused.contains(r#""audit_request_remote_address":"198.51.100.4""#),
        "{text}"
    );
}

// AC-20
#[test]
fn no_handler_sees_the_proxy_headers_from_anyone() {
    let r = rig(&front(Some("x-proxy-ext-"), false));
    let headers = [
        ("authorization", basic(ADMIN)),
        ("x-proxy-user", "alice".to_owned()),
        ("x-proxy-roles", "all".to_owned()),
        ("x-proxy-ext-dept", "eng".to_owned()),
        ("x-oss-proxy-secret", PROXY_SECRET.to_owned()),
        ("x-forwarded-for", "192.0.2.7".to_owned()),
    ];
    let headers: Vec<(&str, &str)> = headers.iter().map(|(n, v)| (*n, v.as_str())).collect();
    // The secret is sent only where it is right: elsewhere it refuses the request.
    for (via, upto) in [
        (Via::Plain, 4),
        (Via::Edge(Some("someone")), 4),
        (Via::Edge(Some("nginx")), 5),
        (Via::Edge(None), 5),
    ] {
        let mut sent = headers[..upto].to_vec();
        sent.push(headers[5]);
        let (status, body) = send(&r, via, "/echo", &sent);
        assert_eq!(status, 200, "{body}");
        assert_eq!(
            json(&body),
            serde_json::json!([
                "x-proxy-user=-",
                "x-proxy-roles=-",
                "x-proxy-ext-dept=-",
                "x-oss-proxy-secret=-",
                "x-forwarded-for=192.0.2.7",
                "x-auth-token=-",
                "query="
            ])
        );
    }
    // A client sending a proxy's headers stays who its credentials say.
    let plain = send(&r, Via::Plain, AUTHINFO, &headers[..3]);
    assert_eq!(json(&plain.1)["user_name"], "admin");
}

// AC-21
#[test]
fn a_proxy_cannot_claim_a_stored_reserved_repeated_or_oversized_user() {
    let r = rig(&front(Some("x-proxy-ext-"), false));
    let put = sent(
        r.server.local_addr(),
        Via::Plain,
        "PUT",
        &format!("{API}/internalusers/carol"),
        &[
            ("authorization", &basic(ADMIN)),
            ("content-type", "application/json"),
        ],
        r#"{"password":"Zz9!longEnough"}"#,
    );
    assert!(put.0 == 200 || put.0 == 201, "{put:?}");
    let as_proxy =
        |headers: &[(&str, &str)]| send(&r, Via::Edge(Some("nginx")), AUTHINFO, headers).0;
    assert_eq!(
        as_proxy(&[("x-proxy-user", "admin")]),
        401,
        "the administrator"
    );
    assert_eq!(as_proxy(&[("x-proxy-user", "carol")]), 401, "a stored user");
    assert_eq!(as_proxy(&[("x-proxy-user", "cert:nginx")]), 401);
    assert_eq!(as_proxy(&[("x-proxy-user", "plugin:x")]), 401);
    assert_eq!(as_proxy(&[("x-proxy-user", "token:x")]), 401);
    assert_eq!(
        as_proxy(&[("x-proxy-user", "opendistro_security_anonymous")]),
        401
    );
    assert_eq!(
        as_proxy(&[("x-proxy-user", "u"), ("x-proxy-roles", "cert:CN=x")]),
        401
    );
    assert_eq!(
        as_proxy(&[("x-proxy-user", "u"), ("x-proxy-ext-a", &"v".repeat(1025))]),
        401
    );
    assert_eq!(
        as_proxy(&[
            ("x-proxy-user", "u"),
            ("x-proxy-ext-a", "1"),
            ("x-proxy-ext-a", "2")
        ]),
        401
    );
    assert_eq!(
        as_proxy(&[("x-proxy-user", "a"), ("x-proxy-user", "b")]),
        401
    );
    assert_eq!(as_proxy(&[("x-proxy-user", &"u".repeat(257))]), 401);
    let roles = vec!["r"; 65].join(",");
    assert_eq!(
        as_proxy(&[("x-proxy-user", "u"), ("x-proxy-roles", &roles)]),
        401
    );
    assert_eq!(
        as_proxy(&[
            ("x-proxy-user", "u"),
            ("x-proxy-roles", "a"),
            ("x-proxy-roles", "b")
        ]),
        401
    );
    let attrs: Vec<(String, String)> = (0..33)
        .map(|i| (format!("x-proxy-ext-a{i}"), "v".to_owned()))
        .collect();
    let mut many = vec![("x-proxy-user", "u")];
    many.extend(attrs.iter().map(|(n, v)| (n.as_str(), v.as_str())));
    assert_eq!(as_proxy(&many), 401, "past the attribute limit");
    // A refused claim stops the chain: valid credentials beside it do not let it in.
    let admin = basic(ADMIN);
    assert_eq!(
        as_proxy(&[("x-proxy-user", "admin"), ("authorization", &admin)]),
        401
    );
    assert_eq!(
        as_proxy(&[("x-proxy-user", "u"), ("x-proxy-roles", "a,b")]),
        200
    );
}
