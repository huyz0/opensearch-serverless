//! Pinned response fields and scoped costs; these are not stock HTTP recordings.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_coordinator::security::MIN_PASSWORD_CHARS;
use serde_json::{Value, json};

use crate::security_authn::{ADMIN, API, INTERVAL, Rig, call, make_user, rig, rig_over};

const INFO: &str = "/_plugins/_security/dashboardsinfo";
const TENANCY: &str = "/_plugins/_security/api/tenancy/config";
const USER: &str = "reader:Rd3r!Password";

fn body(r: &Rig, who: &str, method: &str, path: &str) -> Value {
    let got = call(r, Some(who), method, path, None);
    assert_eq!(got.0, 200, "{method} {path}: {got:?}");
    serde_json::from_str(&got.1).expect("json")
}

#[test]
fn both_information_methods_report_the_exact_pinned_shape_and_real_capabilities() {
    let r = rig();
    make_user(&r, "reader", "Rd3r!Password");
    for (who, name) in [(ADMIN, "admin"), (USER, "reader")] {
        let got = body(&r, who, "GET", INFO);
        assert_eq!(got, body(&r, who, "POST", INFO));
        assert_eq!(got.as_object().expect("object").len(), 15);
        assert_eq!(got["user_name"], name);
        for key in [
            "not_fail_on_forbidden_enabled",
            "resource_sharing_enabled",
            "api_tokens_enabled",
        ] {
            assert_eq!(got[key], false, "{key}: {got}");
        }
        for key in [
            "opensearch_dashboards_mt_enabled",
            "multitenancy_enabled",
            "private_tenant_enabled",
        ] {
            assert_eq!(got[key], true, "{key}: {got}");
        }
        assert_eq!(got["preferred_tenants"], json!([]));
        assert_eq!(got["default_tenant"], "");
        assert_eq!(got["opensearch_dashboards_index"], ".kibana");
        assert_eq!(got["opensearch_dashboards_server_user"], "kibanaserver");
        assert_eq!(got["sign_in_options"], json!(["BASIC"]));
        assert_eq!(got["max_duration_seconds"], 0);
        assert_eq!(
            got["password_validation_error_message"],
            format!("Password must contain at least {MIN_PASSWORD_CHARS} Unicode characters.")
        );
        assert_eq!(
            got["password_validation_regex"],
            format!(
                r"^(?:[\uD800-\uDBFF][\uDC00-\uDFFF]|[^\uD800-\uDFFF]){{{MIN_PASSWORD_CHARS},}}$"
            )
        );
    }
    for method in ["GET", "POST"] {
        assert_eq!(call(&r, None, method, INFO, None).0, 401);
        assert_eq!(call(&r, Some("reader:wrong"), method, INFO, None).0, 401);
    }
}

#[test]
fn tenancy_and_information_reads_cannot_accept_policy_changes() {
    let r = rig();
    make_user(&r, "reader", "Rd3r!Password");
    let tenancy = body(&r, ADMIN, "GET", TENANCY);
    assert_eq!(tenancy.as_object().expect("object").len(), 5);
    let config = body(&r, ADMIN, "GET", &format!("{API}/securityconfig"));
    for key in [
        "multitenancy_enabled",
        "private_tenant_enabled",
        "default_tenant",
        "preferred_tenants",
    ] {
        assert_eq!(tenancy[key], config["config"]["dynamic"]["kibana"][key]);
    }
    assert_eq!(tenancy["sign_in_options"], json!(["BASIC"]));
    assert_eq!(call(&r, Some(USER), "GET", TENANCY, None).0, 403);
    for (method, path) in [("GET", INFO), ("POST", INFO), ("GET", TENANCY)] {
        let reply = call(
            &r,
            Some(ADMIN),
            method,
            path,
            Some(r#"{"multitenancy_enabled":true}"#),
        );
        assert_eq!(reply.0, 400, "{reply:?}");
        let error: Value = serde_json::from_str(&reply.1).expect("json");
        assert_eq!(error["error"]["type"], "illegal_argument_exception");
    }
    assert_eq!(
        call(
            &r,
            Some(ADMIN),
            "PUT",
            TENANCY,
            Some(r#"{"multitenancy_enabled":true}"#)
        )
        .0,
        501
    );
    assert_eq!(body(&r, ADMIN, "GET", TENANCY), tenancy);
}

#[test]
fn metadata_reads_and_refusals_cost_no_warm_requests_on_two_nodes() {
    let store = Arc::new(Emulator::new(1 << 28, 5));
    let a = rig_over(Arc::clone(&store));
    let b = rig_over(Arc::clone(&store));
    let meter = store.meter();
    let cold = meter.total();
    body(&a, ADMIN, "GET", INFO);
    assert_eq!(meter.total() - cold, 5);
    make_user(&a, "reader", "Rd3r!Password");
    for r in [&a, &b] {
        body(r, ADMIN, "GET", INFO);
        body(r, USER, "GET", INFO);
    }
    let (before, read, written) = (meter.total(), meter.bytes_read(), meter.bytes_written());
    for r in [&a, &b] {
        for _ in 0..10 {
            for who in [ADMIN, USER] {
                body(r, who, "GET", INFO);
                body(r, who, "POST", INFO);
            }
            body(r, ADMIN, "GET", TENANCY);
            assert_eq!(call(r, Some(USER), "GET", TENANCY, None).0, 403);
            assert_eq!(call(r, None, "POST", INFO, None).0, 401);
            assert_eq!(call(r, Some(ADMIN), "POST", INFO, Some("{}")).0, 400);
        }
    }
    oss_testkit::budget::check(
        "security.dashboards.warm.requests",
        meter.total() - before,
        "two warm nodes, GET/POST capabilities and refusals",
    );
    assert_eq!(meter.bytes_read(), read);
    assert_eq!(meter.bytes_written(), written);
    let idle = meter.total();
    a.now.fetch_add(INTERVAL * 100, Ordering::SeqCst);
    b.now.fetch_add(INTERVAL * 100, Ordering::SeqCst);
    assert_eq!(meter.total(), idle);
    assert_eq!(meter.count(S3Op::List), 0);
}

#[test]
fn information_preserves_token_identity_without_advertising_redirects() {
    let r = crate::security_jwt::secret_rig();
    let tokens = crate::security_jwt::tokens();
    let token = tokens["valid"]["HS256"].as_str().expect("token");
    let who = format!("raw:Bearer {token}");
    for method in ["GET", "POST"] {
        let got = body(&r, &who, method, INFO);
        assert_eq!(got["user_name"], "jwt-user");
        assert_eq!(got["sign_in_options"], json!(["BASIC"]));
    }
}

#[test]
fn password_capabilities_match_the_servers_unicode_minimum() {
    let r = rig();
    for (i, password) in [
        "1234567",
        "12345678",
        "abcdefgh",
        "😀😀😀😀",
        "😀😀😀😀😀😀😀😀",
        "123456\n",
        "1234567\n",
    ]
    .into_iter()
    .enumerate()
    {
        let sent = json!({"password":password}).to_string();
        let reply = call(
            &r,
            Some(ADMIN),
            "PUT",
            &format!("{API}/internalusers/p{i}"),
            Some(&sent),
        );
        let expected = if password.chars().count() >= MIN_PASSWORD_CHARS {
            201
        } else {
            400
        };
        assert_eq!(reply.0, expected, "case {i}: {reply:?}");
    }
}

#[test]
fn a_booted_node_authorizes_post_for_a_user_without_index_or_admin_grants() {
    let dir = oss_testkit::TempDir::new("dashboards-post-authorizer");
    let n = super::boot_security_dls::node_with(&dir, "{}");
    for method in ["GET", "POST"] {
        let reply = crate::support::request_as(
            n.addr(),
            method,
            INFO,
            None,
            Some(super::boot_security_dls::USER),
        );
        assert_eq!(reply.status, 200, "{}", reply.text());
        let reply = crate::support::request_as(n.addr(), method, INFO, None, None);
        assert_eq!(reply.status, 401);
    }
    let reply = crate::support::request_as(
        n.addr(),
        "GET",
        TENANCY,
        None,
        Some(super::boot_security_dls::USER),
    );
    assert_eq!(reply.status, 403);
}
