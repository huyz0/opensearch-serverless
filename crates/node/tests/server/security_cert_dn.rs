//! docs/specs/security-parity slice 11c: a client certificate named by its whole subject DN,
//! vouched for in its own preface field, is `certdn:<DN>` and is matched against a list of DNs
//! only (ADR 0144).

use crate::security_proxy_rig::*;

// AC-39
#[test]
fn a_whole_dn_is_its_own_identity_and_never_an_attribute_name() {
    let r = rig(&front(None, false));
    let dn = "CN=alice,O=Acme";
    let (status, body) = send(&r, Via::EdgeDn(dn), AUTHINFO, &[]);
    assert_eq!(status, 200, "{body}");
    let info = json(&body);
    assert_eq!(info["user_name"], "certdn:CN=alice,O=Acme");
    assert_eq!(
        info["backend_roles"],
        serde_json::json!(["certdn:CN=alice,O=Acme"])
    );
    // The same text as an attribute value is the attribute identity, never the DN's.
    let (status, body) = send(&r, Via::Edge(Some(dn)), AUTHINFO, &[]);
    assert_eq!(status, 200, "{body}");
    assert_eq!(json(&body)["user_name"], "cert:CN=alice,O=Acme");
}

// AC-39
#[test]
fn a_proxy_listed_by_dn_is_matched_only_by_a_dn_and_cannot_name_a_dn_user() {
    let mut f = front(None, false);
    let p = f.proxy.as_mut().expect("proxy");
    p.subjects = vec![Box::from("CN=nginx,O=Acme")];
    p.subjects_dn = true;
    let r = rig(&f);
    let named = send(
        &r,
        Via::EdgeDn("CN=nginx,O=Acme"),
        AUTHINFO,
        &[("x-proxy-user", "bob")],
    );
    assert_eq!(named.0, 200, "{named:?}");
    assert_eq!(json(&named.1)["user_name"], "bob");
    // The listed text as an attribute value is no proxy: a certificate identity, headers unread.
    let value = send(
        &r,
        Via::Edge(Some("CN=nginx,O=Acme")),
        AUTHINFO,
        &[("x-proxy-user", "bob")],
    );
    assert_eq!(value.0, 200, "{value:?}");
    assert_eq!(json(&value.1)["user_name"], "cert:CN=nginx,O=Acme");
    // A proxy cannot claim a DN identity or role.
    for (header, claim) in [
        ("x-proxy-user", "certdn:CN=admin,O=Acme"),
        ("x-proxy-roles", "certdn:CN=admin,O=Acme"),
    ] {
        let mut headers = vec![("x-proxy-user", "bob")];
        if header == "x-proxy-user" {
            headers[0].1 = claim;
        } else {
            headers.push((header, claim));
        }
        let got = send(&r, Via::EdgeDn("CN=nginx,O=Acme"), AUTHINFO, &headers);
        assert_eq!(got.0, 401, "{header}: {got:?}");
    }
}
