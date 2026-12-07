//! docs/specs/security-parity slice 3b: anonymous login and the client address `authinfo`
//! answers (ADR 0140).

use crate::security_authn::ADMIN;
use crate::security_proxy::{AUTHINFO, Via, basic, json, rig, send};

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
        proxy: None,
        anonymous: true,
    });
    let anon = send(&on, Via::Plain, AUTHINFO, &[]);
    assert_eq!(anon.0, 200, "{anon:?}");
    let v = json(&anon.1);
    assert_eq!(v["user_name"], "opendistro_security_anonymous");
    assert_eq!(
        v["backend_roles"],
        serde_json::json!(["opendistro_security_anonymous_backendrole"])
    );
    let asked = send(
        &on,
        Via::Plain,
        &format!("{AUTHINFO}?auth_type=anonymous"),
        &[("authorization", &basic("admin:wrong"))],
    );
    assert_eq!(json(&asked.1)["user_name"], "opendistro_security_anonymous");
    assert_eq!(
        send(
            &on,
            Via::Plain,
            AUTHINFO,
            &[("authorization", &basic("admin:wrong"))]
        )
        .0,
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
