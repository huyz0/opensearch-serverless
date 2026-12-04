//! `dashboardsinfo` and `tenancy/config`, what Dashboards asks at login
//! (docs/specs/security-dashboards/SPEC.md).

use crate::security_authn::{ADMIN, call, make_user, rig};

use serde_json::Value;

const INFO: &str = "/_plugins/_security/dashboardsinfo";
const TENANCY: &str = "/_plugins/_security/api/tenancy/config";

// AC-1
#[test]
fn dashboardsinfo_tells_dashboards_who_and_that_tenancy_is_off() {
    let r = rig();
    let got = call(&r, Some(ADMIN), "GET", INFO, None);
    assert_eq!(got.0, 200, "{}", got.1);
    let body: Value = serde_json::from_str(&got.1).expect("json");
    assert_eq!(body["user_name"], "admin");
    assert_eq!(body["multitenancy_enabled"], false);
    assert_eq!(body["opensearch_dashboards_mt_enabled"], false);
    assert_eq!(body["private_tenant_enabled"], false);
    assert_eq!(body["default_tenant"], "");
    assert_eq!(body["opensearch_dashboards_index"], ".kibana");
    assert_eq!(body["opensearch_dashboards_server_user"], "kibanaserver");
    assert_eq!(body["not_fail_on_forbidden_enabled"], false);
    assert_eq!(body["sign_in_options"], serde_json::json!(["BASIC"]));
}

// AC-1: any signed-in user may ask, not only an administrator.
#[test]
fn dashboardsinfo_answers_a_user_with_no_admin_role() {
    let r = rig();
    make_user(&r, "reader", "Rd3r!Password");
    let got = call(&r, Some("reader:Rd3r!Password"), "GET", INFO, None);
    assert_eq!(got.0, 200, "{}", got.1);
    let body: Value = serde_json::from_str(&got.1).expect("json");
    assert_eq!(body["user_name"], "reader");
    assert_eq!(call(&r, None, "GET", INFO, None).0, 401);
}

// AC-2
#[test]
fn the_tenancy_config_is_read_by_an_administrator_and_not_changed() {
    let r = rig();
    let got = call(&r, Some(ADMIN), "GET", TENANCY, None);
    assert_eq!(got.0, 200, "{}", got.1);
    let body: Value = serde_json::from_str(&got.1).expect("json");
    assert_eq!(body["multitenancy_enabled"], false);
    assert_eq!(body["private_tenant_enabled"], false);
    assert_eq!(body["default_tenant"], "");
    let put = call(
        &r,
        Some(ADMIN),
        "PUT",
        TENANCY,
        Some(r#"{"multitenancy_enabled":true}"#),
    );
    assert_eq!(put.0, 501, "{}", put.1);
    assert!(put.1.contains("multi-tenancy"), "{}", put.1);
    make_user(&r, "reader", "Rd3r!Password");
    let denied = call(&r, Some("reader:Rd3r!Password"), "GET", TENANCY, None);
    assert_eq!(denied.0, 403, "{}", denied.1);
}

// ADR 0121: the answers say what `securityconfig` says of tenancy.
#[test]
fn the_tenancy_answers_agree_with_the_security_config() {
    let r = rig();
    let json = |path: &str| -> Value {
        let got = call(&r, Some(ADMIN), "GET", path, None);
        assert_eq!(got.0, 200, "{path}: {}", got.1);
        serde_json::from_str(&got.1).expect("json")
    };
    let kibana =
        json("/_plugins/_security/api/securityconfig")["config"]["dynamic"]["kibana"].clone();
    let info = json(INFO);
    let tenancy = json(TENANCY);
    for answer in [&info, &tenancy] {
        assert_eq!(
            answer["multitenancy_enabled"],
            kibana["multitenancy_enabled"]
        );
        assert_eq!(
            answer["private_tenant_enabled"],
            kibana["private_tenant_enabled"]
        );
        assert_eq!(answer["default_tenant"], kibana["default_tenant"]);
    }
    assert_eq!(info["opensearch_dashboards_index"], kibana["index"]);
    assert_eq!(
        info["opensearch_dashboards_server_user"],
        kibana["server_username"]
    );
}
