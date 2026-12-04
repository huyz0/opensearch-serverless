//! `whoami` and `health` (docs/specs/security-probes/SPEC.md).

use crate::security_authn::{ADMIN, call, make_user, rig};

use serde_json::{Value, json};

// AC-1
#[test]
fn whoami_says_whether_the_caller_is_an_administrator() {
    let r = rig();
    make_user(&r, "reader", "Rd3r!Password");
    for method in ["GET", "POST"] {
        let path = "/_plugins/_security/whoami";
        let admin = call(&r, Some(ADMIN), method, path, None);
        assert_eq!(admin.0, 200, "{}", admin.1);
        let v: Value = serde_json::from_str(&admin.1).expect("json");
        assert_eq!(
            v,
            json!({"dn": null, "is_admin": true, "is_node_certificate_request": false})
        );
        let user = call(&r, Some("reader:Rd3r!Password"), method, path, None);
        let v: Value = serde_json::from_str(&user.1).expect("json");
        assert_eq!((user.0, &v["is_admin"]), (200, &json!(false)));
        assert_eq!(call(&r, None, method, path, None).0, 401);
    }
}

// AC-2
#[test]
fn health_answers_up_to_a_signed_in_caller() {
    let r = rig();
    for method in ["GET", "POST"] {
        let path = "/_plugins/_security/health";
        let got = call(&r, Some(ADMIN), method, path, None);
        assert_eq!(got.0, 200, "{}", got.1);
        let v: Value = serde_json::from_str(&got.1).expect("json");
        assert_eq!(
            v,
            json!({"message": null, "mode": "strict", "status": "UP"})
        );
        assert_eq!(call(&r, None, method, path, None).0, 401);
    }
}
