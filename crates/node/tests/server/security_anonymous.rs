//! docs/specs/security-parity slice 3b: anonymous login and the client address `authinfo`
//! answers (ADR 0140).

use crate::security_authn::ADMIN;
use crate::security_proxy_rig::{AUTHINFO, Via, basic, json, rig, send};

use oss_node::security_setting::FrontSettings;
use serde_json::Value;

// AC-22
#[test]
fn anonymous_login_is_off_by_default_and_never_a_fallback_for_bad_credentials() {
    let off = rig(&FrontSettings::default());
    assert_eq!(send(&off, Via::Plain, AUTHINFO, &[]).0, 401);
    assert_eq!(
        send(
            &off,
            Via::Plain,
            &format!("{AUTHINFO}?auth_type=anonymous"),
            &[]
        )
        .0,
        401
    );
    let on = rig(&FrontSettings {
        anonymous: true,
        ..FrontSettings::default()
    });
    let anon = send(&on, Via::Plain, AUTHINFO, &[]);
    assert_eq!(anon.0, 200, "{anon:?}");
    let v = json(&anon.1);
    assert_eq!(v["user_name"], "opendistro_security_anonymous");
    assert_eq!(
        v["backend_roles"],
        serde_json::json!(["opendistro_security_anonymous_backendrole"])
    );
    // Credentials sent are always checked: auth_type=anonymous does not skip them.
    let asked = format!("{AUTHINFO}?auth_type=anonymous");
    let wrong = basic("admin:wrong");
    assert_eq!(
        send(&on, Via::Plain, &asked, &[("authorization", &wrong)]).0,
        401
    );
    let right = basic(ADMIN);
    let admin = send(&on, Via::Plain, &asked, &[("authorization", &right)]);
    assert_eq!(json(&admin.1)["user_name"], "admin");
    let anon = send(&on, Via::Plain, &asked, &[]);
    assert_eq!(json(&anon.1)["user_name"], "opendistro_security_anonymous");
    let encoded = format!("{AUTHINFO}?auth_type=basic&auth%5Ftype=anonymous");
    assert_eq!(
        json(&send(&on, Via::Plain, &encoded, &[]).1)["user_name"],
        "opendistro_security_anonymous",
        "decoded, the last wins"
    );
    assert_eq!(
        send(&on, Via::Plain, AUTHINFO, &[("authorization", &wrong)]).0,
        401
    );
    let basic_type = format!("{AUTHINFO}?auth_type=basic");
    assert_eq!(send(&on, Via::Plain, &basic_type, &[]).0, 401);
    let admin = send(
        &on,
        Via::Plain,
        AUTHINFO,
        &[("authorization", &basic(ADMIN))],
    );
    assert_eq!(json(&admin.1)["user_name"], "admin");
    let grpc = send(&on, Via::Grpc, AUTHINFO, &[]);
    assert_eq!(
        grpc,
        (400, "Anonymous auth not supported over gRPC".to_owned())
    );
}

// AC-23
#[test]
fn authinfo_answers_the_address_the_edge_vouched_for() {
    let r = rig(&FrontSettings::default());
    let auth = basic(ADMIN);
    let edge = send(&r, Via::Edge(None), AUTHINFO, &[("authorization", &auth)]);
    assert_eq!(json(&edge.1)["remote_address"], "198.51.100.4:7000");
    let plain = send(
        &r,
        Via::Plain,
        AUTHINFO,
        &[("authorization", &auth), ("x-forwarded-for", "192.0.2.7")],
    );
    assert_eq!(
        json(&plain.1)["remote_address"],
        Value::Null,
        "a client's X-Forwarded-For is never read"
    );
}

// AC-22
#[test]
fn no_stored_user_may_take_the_anonymous_name() {
    let r = rig(&FrontSettings::default());
    let admin = basic(ADMIN);
    let put = crate::security_proxy_rig::sent_as(
        &r,
        "PUT",
        "/_plugins/_security/api/internalusers/opendistro_security_anonymous",
        &admin,
        r#"{"password":"Zz9!longEnough"}"#,
    );
    assert_eq!(put.0, 403, "{put:?}");
    assert!(put.1.contains("is reserved"), "{put:?}");
    let patch = crate::security_proxy_rig::sent_as(
        &r,
        "PATCH",
        "/_plugins/_security/api/internalusers",
        &admin,
        r#"[{"op":"add","path":"/opendistro_security_anonymous","value":{"password":"Zz9!longEnough"}}]"#,
    );
    assert_eq!(patch.0, 403, "{patch:?}");
}
