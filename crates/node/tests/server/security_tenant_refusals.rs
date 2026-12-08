//! Unsupported tenant namespaces are refused before shared data can be reached.

use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op};
use serde_json::Value;

use super::boot_security_dls::{USER, admin};
use super::boot_security_tenants::{node, with};
use crate::security_authn::{ADMIN, API, Rig, call, make_user, rig_over};
use crate::support;
use oss_testkit::TempDir;

#[test]
fn a_read_only_global_tenant_refuses_an_alias_to_saved_objects() {
    let dir = TempDir::new("tenant-alias-refusal");
    let n = node(&dir);
    for (tenant, id) in [("team-a", "7"), ("private", "8")] {
        let path = format!("/.kibana_1/_doc/{id}");
        typed_unsupported(with(&n, USER, "PUT", &path, &[tenant], Some(r#"{"a":7}"#)));
        assert_eq!(admin(&n, "GET", &path, None).0, 404);
    }
    let alias = admin(
        &n,
        "POST",
        "/_aliases",
        Some(r#"{"actions":[{"add":{"index":".kibana_1","alias":"docs-dashboard"}}]}"#),
    );
    assert_eq!(alias.0, 200, "{alias:?}");
    let refused = with(
        &n,
        USER,
        "PUT",
        "/docs-dashboard/_doc/9",
        &["global"],
        Some(r#"{"a":9}"#),
    );
    assert_eq!(refused.0, 403, "{refused:?}");
    assert_eq!(admin(&n, "GET", "/.kibana_1/_doc/9", None).0, 404);
}

fn selected(r: &Rig, who: Option<&str>, tenant: &[&str], path: &str) -> (u16, String) {
    let headers: Vec<_> = tenant.iter().map(|t| ("securitytenant", *t)).collect();
    let reply = support::request_with(r.server.local_addr(), "GET", path, None, who, &headers);
    (reply.status, reply.text())
}

fn typed_unsupported(reply: (u16, String)) {
    assert_eq!(reply.0, 501, "{reply:?}");
    let json: Value = serde_json::from_str(&reply.1).expect("json");
    assert_eq!(
        json["error"]["type"], "unsupported_operation_exception",
        "{reply:?}"
    );
}

#[test]
fn two_nodes_refuse_nonisolated_tenants_without_warm_store_requests() {
    let store = Arc::new(Emulator::new(1 << 28, 5));
    let a = rig_over(Arc::clone(&store));
    let b = rig_over(Arc::clone(&store));
    // The refusal path is the one with tenancy switched off.
    for r in [&a, &b] {
        r.state
            .tenancy_switches()
            .enabled
            .store(false, std::sync::atomic::Ordering::Relaxed);
    }
    make_user(&a, "u", "Zz9!longEnough");
    for (path, body) in [
        ("tenants/team-a", "{}"),
        (
            "roles/tenant-reader",
            r#"{"tenant_permissions":[{"tenant_patterns":["team-a","global_tenant"],"allowed_actions":["kibana_all_read"]}]}"#,
        ),
        ("rolesmapping/tenant-reader", r#"{"users":["u"]}"#),
    ] {
        let reply = call(&a, Some(ADMIN), "PUT", &format!("{API}/{path}"), Some(body));
        assert_eq!(reply.0, 201, "{reply:?}");
    }
    let info = "/_plugins/_security/authinfo";
    for r in [&a, &b] {
        assert_eq!(selected(r, Some(USER), &[], info).0, 200);
        assert_eq!(selected(r, Some(ADMIN), &[], info).0, 200);
    }
    let meter = store.meter();
    let (before, read, written) = (meter.total(), meter.bytes_read(), meter.bytes_written());
    for r in [&a, &b] {
        for tenant in ["team-a", "private", "__user__", "u"] {
            for path in [info, "/docs/_count", "/no/such/path"] {
                typed_unsupported(selected(r, Some(USER), &[tenant], path));
            }
        }
        typed_unsupported(selected(r, Some(ADMIN), &["team-a"], info));
        typed_unsupported(selected(r, Some(ADMIN), &["private"], info));
        for tenant in ["", "global", "__global__", "global_tenant"] {
            assert_eq!(selected(r, Some(USER), &[tenant], info).0, 200);
        }
        assert_eq!(selected(r, Some(USER), &["nope"], info).0, 403);
        assert_eq!(selected(r, Some(USER), &["team-a", "team-a"], info).0, 400);
        assert_eq!(selected(r, None, &["team-a"], info).0, 401);
        assert_eq!(selected(r, Some("u:wrong"), &["team-a"], info).0, 401);
    }
    oss_testkit::budget::check(
        "security.tenant_refusal.warm.requests",
        meter.total() - before,
        "two warm nodes, supported and refused selections",
    );
    assert_eq!(meter.bytes_read(), read);
    assert_eq!(meter.bytes_written(), written);
    assert_eq!(meter.count(S3Op::List), 0);
}

#[test]
fn a_username_equal_to_global_does_not_grant_or_upgrade_the_shared_tenant() {
    let dir = TempDir::new("tenant-global-name");
    let n = node(&dir);
    assert_eq!(
        admin(
            &n,
            "PUT",
            &format!("{API}/internalusers/global_tenant"),
            Some(r#"{"password":"Zz9!longEnough"}"#)
        )
        .0,
        201
    );
    let who = "global_tenant:Zz9!longEnough";
    let info = "/_plugins/_security/authinfo";
    assert_eq!(with(&n, who, "GET", info, &["global"], None).0, 403);
    for (path, body) in [
        (
            "roles/global-reader",
            r#"{"index_permissions":[{"index_patterns":["*"],"allowed_actions":["indices_all"]}],"tenant_permissions":[{"tenant_patterns":["global_tenant"],"allowed_actions":["kibana_all_read"]}]}"#,
        ),
        (
            "rolesmapping/global-reader",
            r#"{"users":["global_tenant"]}"#,
        ),
    ] {
        let reply = admin(&n, "PUT", &format!("{API}/{path}"), Some(body));
        assert_eq!(reply.0, 201, "{reply:?}");
    }
    assert_eq!(with(&n, who, "GET", info, &["global"], None).0, 200);
    let path = "/.kibana_1/_doc/10";
    let denied = with(&n, who, "PUT", path, &["global"], Some("{}"));
    assert_eq!(denied.0, 403, "{denied:?}");
    assert_eq!(admin(&n, "GET", path, None).0, 404);
    for name in ["private", "__user__"] {
        typed_unsupported(with(&n, who, "GET", info, &[name], None));
    }
}
