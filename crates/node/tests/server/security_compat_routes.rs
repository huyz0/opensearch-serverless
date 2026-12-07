//! Stock 3.10 route forms (docs/specs/security-parity/SPEC.md, slice 2): the
//! `/_opendistro/_security` prefix, `POST authinfo`, the singular `user` and
//! `actiongroup` routes, `PUT` of a whole kind and the per-user cache flush.

use crate::security_authn::{ADMIN, API, call, make_user, rig};
use crate::support;

use oss_blob::{BlobStore, S3Op};
use serde_json::{Value, json};

// Measured on the emulator; see the S3 request budget of slice 2.
const ROLE_PUT_GETS: u64 = 9;
const ROLE_PUT_PUTS: u64 = 4;
const MAPPING_PUT_GETS: u64 = 15;
const MAPPING_PUT_PUTS: u64 = 4;

const DEPRECATED: &str =
    "[_opendistro/_security] is a deprecated endpoint path. Please use _plugins/_security instead.";

fn json_of(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("{e}: {text}"))
}

// docs/specs/security-parity AC-10
#[test]
fn the_opendistro_prefix_serves_every_route_with_a_deprecation_warning() {
    let r = rig();
    make_user(&r, "reader", "Rd3r!Password");
    let addr = r.server.local_addr();
    let legacy = support::request_as(
        addr,
        "GET",
        "/_opendistro/_security/authinfo",
        None,
        Some(ADMIN),
    );
    assert_eq!(legacy.status, 200, "{}", legacy.text());
    let warning = legacy.header("warning").unwrap_or_default();
    assert!(warning.contains(DEPRECATED), "{warning}");
    let current = support::request_as(
        addr,
        "GET",
        "/_plugins/_security/authinfo",
        None,
        Some(ADMIN),
    );
    assert_eq!(current.header("warning"), None);
    let user = call(
        &r,
        Some(ADMIN),
        "GET",
        "/_opendistro/_security/api/internalusers/reader",
        None,
    );
    assert_eq!(user.0, 200, "{}", user.1);
    assert!(json_of(&user.1).get("reader").is_some(), "{}", user.1);
    // The action table is the successor route's: a non-administrator is refused alike.
    let refused = call(
        &r,
        Some("reader:Rd3r!Password"),
        "GET",
        "/_opendistro/_security/api/roles",
        None,
    );
    let plugin = call(
        &r,
        Some("reader:Rd3r!Password"),
        "GET",
        &format!("{API}/roles"),
        None,
    );
    assert_eq!(
        (refused.0, json_of(&refused.1)),
        (plugin.0, json_of(&plugin.1))
    );
    assert_eq!(
        call(&r, None, "GET", "/_opendistro/_security/authinfo", None).0,
        401
    );
    assert_eq!(
        call(
            &r,
            Some(ADMIN),
            "GET",
            "/_opendistro/_securityx/authinfo",
            None
        )
        .0,
        400
    );
}

// docs/specs/security-parity AC-11
#[test]
fn authinfo_answers_post_as_it_answers_get() {
    let r = rig();
    let get = call(&r, Some(ADMIN), "GET", "/_plugins/_security/authinfo", None);
    let post = call(
        &r,
        Some(ADMIN),
        "POST",
        "/_plugins/_security/authinfo",
        None,
    );
    assert_eq!(post.0, 200, "{}", post.1);
    assert_eq!(json_of(&get.1), json_of(&post.1));
}

// docs/specs/security-parity AC-12
#[test]
fn the_singular_routes_read_write_and_delete_their_kinds() {
    let r = rig();
    let put = call(
        &r,
        Some(ADMIN),
        "PUT",
        &format!("{API}/user/carol"),
        Some(r#"{"password":"C4rol!Password"}"#),
    );
    assert_eq!(put.0, 201, "{}", put.1);
    let one = call(&r, Some(ADMIN), "GET", &format!("{API}/user/carol"), None);
    let plural = call(
        &r,
        Some(ADMIN),
        "GET",
        &format!("{API}/internalusers/carol"),
        None,
    );
    assert_eq!((one.0, json_of(&one.1)), (200, json_of(&plural.1)));
    let list = call(&r, Some(ADMIN), "GET", &format!("{API}/user"), None);
    assert!(json_of(&list.1).get("carol").is_some(), "{}", list.1);
    let group = call(
        &r,
        Some(ADMIN),
        "PUT",
        &format!("{API}/actiongroup/g1"),
        Some(r#"{"allowed_actions":["indices:data/read/search"]}"#),
    );
    assert_eq!(group.0, 201, "{}", group.1);
    let groups = call(&r, Some(ADMIN), "GET", &format!("{API}/actiongroup"), None);
    assert!(json_of(&groups.1).get("g1").is_some(), "{}", groups.1);
    assert_eq!(
        call(
            &r,
            Some(ADMIN),
            "DELETE",
            &format!("{API}/actiongroup/g1"),
            None
        )
        .0,
        200
    );
    assert_eq!(
        call(
            &r,
            Some(ADMIN),
            "GET",
            &format!("{API}/actiongroups/g1"),
            None
        )
        .0,
        404
    );
    assert_eq!(
        call(
            &r,
            Some("carol:C4rol!Password"),
            "GET",
            &format!("{API}/user"),
            None
        )
        .0,
        403
    );
}

// docs/specs/security-parity AC-13
#[test]
fn a_put_of_a_whole_kind_checks_every_document_before_writing() {
    let r = rig();
    let body = r#"{"r1":{"cluster_permissions":["cluster_monitor"]},"r2":{"index_permissions":[{"index_patterns":["logs"],"allowed_actions":["read"]}]}}"#;
    let put = call(&r, Some(ADMIN), "PUT", &format!("{API}/roles"), Some(body));
    assert_eq!(
        (put.0, json_of(&put.1)),
        (200, json!({"status":"OK","message":"Resources updated."}))
    );
    for name in ["r1", "r2"] {
        assert_eq!(
            call(&r, Some(ADMIN), "GET", &format!("{API}/roles/{name}"), None).0,
            200
        );
    }
    // One invalid document refuses the whole body before anything is written.
    let bad = r#"{"r3":{"cluster_permissions":["cluster_monitor"]},"r4":{"nonsense":1}}"#;
    assert_eq!(
        call(&r, Some(ADMIN), "PUT", &format!("{API}/roles"), Some(bad)).0,
        400
    );
    assert_eq!(
        call(&r, Some(ADMIN), "GET", &format!("{API}/roles/r3"), None).0,
        404
    );
    for (body, message) in [
        (
            "[]",
            "Request body must be a non-empty object keyed by resource name.",
        ),
        (
            "{}",
            "Request body must be a non-empty object keyed by resource name.",
        ),
        ("{", "Request body must be valid JSON."),
        (r#"{"r5":[]}"#, "Resource 'r5' must be a JSON object."),
    ] {
        let got = call(
            &r,
            Some(ADMIN),
            "PUT",
            &format!("{API}/rolesmapping"),
            Some(body),
        );
        assert_eq!(
            (got.0, json_of(&got.1)["message"].clone()),
            (400, json!(message)),
            "{body}"
        );
    }
    let many: Vec<String> = (0..101)
        .map(|i| format!(r#""g{i}":{{"allowed_actions":["read"]}}"#))
        .collect();
    let over = call(
        &r,
        Some(ADMIN),
        "PUT",
        &format!("{API}/actiongroups"),
        Some(&format!("{{{}}}", many.join(","))),
    );
    assert_eq!(
        json_of(&over.1)["message"],
        json!("Request contains 101 resources; the maximum is 100.")
    );
    let shipped = call(
        &r,
        Some(ADMIN),
        "PUT",
        &format!("{API}/roles"),
        Some(r#"{"all_access":{}}"#),
    );
    assert_eq!(shipped.0, 403, "{}", shipped.1);
    // Stock takes no whole-kind PUT of users or tenants.
    assert_eq!(
        call(
            &r,
            Some(ADMIN),
            "PUT",
            &format!("{API}/internalusers"),
            Some("{}")
        )
        .0,
        405
    );
}

// docs/specs/security-parity AC-14
#[test]
fn a_per_user_cache_flush_answers_as_stock_and_only_to_administrators() {
    let r = rig();
    make_user(&r, "dave", "D4ve!Password");
    assert_eq!(
        call(
            &r,
            Some("dave:D4ve!Password"),
            "GET",
            "/_plugins/_security/authinfo",
            None
        )
        .0,
        200
    );
    let got = call(
        &r,
        Some(ADMIN),
        "DELETE",
        &format!("{API}/cache/user/dave"),
        None,
    );
    assert_eq!(
        (got.0, json_of(&got.1)),
        (
            200,
            json!({"status":"OK","message":"Cache invalidated for user: dave"})
        )
    );
    assert_eq!(
        call(
            &r,
            Some("dave:D4ve!Password"),
            "GET",
            "/_plugins/_security/authinfo",
            None
        )
        .0,
        200
    );
    assert_eq!(
        call(
            &r,
            Some("dave:D4ve!Password"),
            "DELETE",
            &format!("{API}/cache/user/dave"),
            None
        )
        .0,
        403
    );
}

// docs/specs/security-parity AC-14
#[test]
fn a_flush_makes_a_remembered_login_check_again() {
    let r = rig();
    make_user(&r, "erin", "Er1n!Password");
    let auth = oss_node::security_auth::Authenticator::new(
        std::sync::Arc::clone(&r.state),
        std::sync::Arc::clone(&r.clock),
    );
    for _ in 0..2 {
        assert!(auth.authenticate("erin", "Er1n!Password").is_ok());
    }
    assert_eq!(auth.checked(), 1, "the second login is remembered");
    let flushed = call(
        &r,
        Some(ADMIN),
        "DELETE",
        &format!("{API}/cache/user/erin"),
        None,
    );
    assert_eq!(flushed.0, 200, "{}", flushed.1);
    assert!(auth.authenticate("erin", "Er1n!Password").is_ok());
    assert_eq!(auth.checked(), 2, "a flush is not answered from memory");
    assert!(auth.authenticate("erin", "Er1n!Password").is_ok());
    assert_eq!(auth.checked(), 2, "remembered again after the check");
    // Another user's flush leaves this one remembered, unless they share a
    // bucket; "frank" does not share erin's.
    call(
        &r,
        Some(ADMIN),
        "DELETE",
        &format!("{API}/cache/user/frank"),
        None,
    );
    assert!(auth.authenticate("erin", "Er1n!Password").is_ok());
    assert_eq!(auth.checked(), 2, "another user's flush is not erin's");
    call(&r, Some(ADMIN), "DELETE", &format!("{API}/cache"), None);
    assert!(auth.authenticate("erin", "Er1n!Password").is_ok());
    assert_eq!(auth.checked(), 3, "the whole-cache flush too");
}

fn gets_and_puts(r: &crate::security_authn::Rig) -> (u64, u64) {
    let m = r.store.meter();
    let gets = [S3Op::Get, S3Op::GetRange, S3Op::Head]
        .map(|op| m.count(op))
        .iter()
        .sum();
    (gets, m.count(S3Op::Put))
}

// docs/specs/security-parity AC-13
#[test]
fn a_put_of_a_whole_kind_costs_what_a_bulk_patch_costs() {
    let r = rig();
    let measure = |path: &str, body: &str| {
        let before = gets_and_puts(&r);
        let done = call(&r, Some(ADMIN), "PUT", &format!("{API}/{path}"), Some(body));
        assert_eq!(done.0, 200, "{}", done.1);
        let after = gets_and_puts(&r);
        (after.0 - before.0, after.1 - before.1)
    };
    let roles = r#"{"c1":{"cluster_permissions":["cluster_monitor"]},"c2":{"cluster_permissions":["cluster_monitor"]}}"#;
    let patch = r#"[{"op":"add","path":"/p1","value":{"cluster_permissions":["cluster_monitor"]}},{"op":"add","path":"/p2","value":{"cluster_permissions":["cluster_monitor"]}}]"#;
    let put = measure("roles", roles);
    let before = gets_and_puts(&r);
    assert_eq!(
        call(
            &r,
            Some(ADMIN),
            "PATCH",
            &format!("{API}/roles"),
            Some(patch)
        )
        .0,
        200
    );
    let after = gets_and_puts(&r);
    let patched = (after.0 - before.0, after.1 - before.1);
    assert!(
        put.0 <= patched.0 && put.1 == patched.1,
        "no dearer than a bulk patch of the same adds: {put:?} vs {patched:?}"
    );
    assert_eq!(put, (ROLE_PUT_GETS, ROLE_PUT_PUTS), "two new roles");
    // A mapping also reads the role it maps.
    let mappings = measure(
        "rolesmapping",
        r#"{"c1":{"users":["u"]},"c2":{"users":["u"]}}"#,
    );
    assert_eq!(
        mappings,
        (MAPPING_PUT_GETS, MAPPING_PUT_PUTS),
        "two new mappings"
    );
    assert_eq!(r.store.meter().count(S3Op::List), 0);
}

// docs/specs/security-parity AC-10
#[test]
fn every_security_route_answers_under_the_legacy_prefix() {
    let r = rig();
    make_user(&r, "reader", "Rd3r!Password");
    let blobs = std::sync::Arc::clone(&r.store) as std::sync::Arc<dyn oss_blob::BlobStore>;
    let service =
        oss_node::security_route::SecurityService::new(&blobs, "", 1 << 16, 4).expect("service");
    let listed = oss_node::security_route::all(
        oss_rest::Router::new(),
        &std::sync::Arc::new(service),
        &r.state,
        &std::sync::Arc::new(oss_node::security_certs::Certificates::new("n1", "c")),
    )
    .expect("routes")
    .routes();
    let mut seen = 0;
    for (method, pattern) in listed {
        let (Some(method), Some(rest)) = (method, pattern.strip_prefix("/_plugins/_security"))
        else {
            continue;
        };
        let path: String = rest
            .split('/')
            .map(|s| if s.starts_with('{') { "x" } else { s })
            .collect::<Vec<_>>()
            .join("/");
        let legacy = format!("/_opendistro/_security{path}");
        let got = call(
            &r,
            Some("reader:Rd3r!Password"),
            method.as_str(),
            &legacy,
            None,
        );
        assert!(
            got.0 != 405 && !got.1.contains("no handler found"),
            "{method:?} {legacy}: {got:?}"
        );
        seen += 1;
    }
    assert!(seen > 40, "{seen} routes checked");
}
