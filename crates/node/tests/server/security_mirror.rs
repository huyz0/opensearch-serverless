//! A route node whose security configuration is the stock cluster's mirror
//! (docs/specs/unlisted-indices/SPEC.md, AC-36 and AC-37).

use crate::security_stored_config::{ADMIN, call, rig, settings};
use crate::support;
use oss_blob::register::ABSENT_GENERATION;
use oss_blob::{BlobStore, SliceSource, SwapOutcome};
use oss_format::{MirrorPointer, mirror_body_key};
use serde_json::json;
use std::sync::atomic::Ordering;

fn wall() -> u64 {
    u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

/// Publishes a mirror under `stock/` holding `ann` (password `Ann!long9`)
/// mapped to `reader`, as a member would.
fn publish(store: &dyn BlobStore, cluster: &str) {
    let hash = bcrypt::hash("Ann!long9", 4).unwrap();
    let body = json!({
        "internalusers": {"ann": {"hash": hash, "backend_roles": ["dev"]}},
        "roles": {"reader": {"cluster_permissions": ["cluster_monitor"]}},
        "rolesmapping": {"reader": {"users": ["ann"]}},
        "config": {"config": {"dynamic": {"authc": {"basic": {
            "http_enabled": true, "order": 0,
            "http_authenticator": {"type": "basic", "challenge": true},
            "authentication_backend": {"type": "intern"}
        }}}}},
    })
    .to_string()
    .into_bytes();
    let key = mirror_body_key(&body, "n1");
    let mut buf = vec![0u8; 4096];
    store
        .create_if_absent(
            &format!("stock/security-mirror/body/{key}"),
            &mut SliceSource::new(&body),
            &mut buf,
        )
        .unwrap();
    let pointer = MirrorPointer {
        body: key,
        body_len: u64::try_from(body.len()).unwrap(),
        cluster_uuid: cluster.to_owned(),
        index_uuid: "i".to_owned(),
        state: (1, 1),
        docs: [None; 8],
        checked_at_millis: wall(),
        heartbeat_seconds: 60,
        retired: Vec::new(),
    };
    let applied = store
        .swap_register(
            "stock/security-mirror/pointer",
            ABSENT_GENERATION,
            &pointer.encode().unwrap(),
        )
        .unwrap();
    assert!(matches!(applied, SwapOutcome::Applied(_)));
}

fn authinfo(r: &crate::security_stored_config::Rig, auth: &str) -> (u16, String) {
    call(r, auth, "GET", "/account", None)
}

#[test]
fn a_stock_source_serves_the_mirror_refuses_edits_and_fails_closed_when_old() {
    let r = rig();
    publish(r.store.as_ref(), "c1");
    r.runtime.apply(&settings(&[
        ("serverless.security.source", "stock"),
        ("serverless.stock.base", "stock/"),
        ("serverless.security.stock_cluster_uuid", "c1"),
    ]));
    // A user only the stock cluster holds logs in with its roles.
    let (status, body) = authinfo(&r, "ann:Ann!long9");
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("reader") && body.contains("dev"), "{body}");
    // The static administrator still does; edits here are refused.
    let put = call(
        &r,
        ADMIN,
        "PUT",
        "/internalusers/bob",
        Some(r#"{"password":"Zz9!longEnough"}"#),
    );
    assert_eq!(put.0, 400, "{put:?}");
    assert!(put.1.contains("serverless.security.source"), "{put:?}");
    // Only basic credentials sign in: this node's own token domains are not the stock cluster's.
    let bearer = support::request_as(
        r.server.local_addr(),
        "GET",
        "/_plugins/_security/api/account",
        None,
        Some("raw:Bearer abc.def.ghi"),
    );
    assert_eq!(bearer.status, 401);
    // Past max age plus the 30 s allowance, only the static administrator is known.
    r.now.fetch_add(331_000, Ordering::SeqCst);
    assert_eq!(authinfo(&r, "ann:Ann!long9").0, 401);
    // The node-local static administrator stays, to fix the settings.
    assert_eq!(authinfo(&r, ADMIN).0, 200);
}

#[test]
fn another_cluster_or_no_pin_serves_nothing_and_native_serves_its_own() {
    let r = rig();
    publish(r.store.as_ref(), "c2");
    r.runtime.apply(&settings(&[
        ("serverless.security.source", "stock"),
        ("serverless.stock.base", "stock/"),
        ("serverless.security.stock_cluster_uuid", "c1"),
    ]));
    assert_eq!(authinfo(&r, "ann:Ann!long9").0, 401);
    assert_eq!(authinfo(&r, ADMIN).0, 200);
    r.runtime.apply(&settings(&[
        ("serverless.security.source", "stock"),
        ("serverless.stock.base", "stock/"),
    ]));
    assert_eq!(authinfo(&r, "ann:Ann!long9").0, 401);
    // Back to native: the stock cluster's users are not known here.
    r.runtime.apply(&settings(&[]));
    assert_eq!(authinfo(&r, "ann:Ann!long9").0, 401);
    assert_eq!(authinfo(&r, ADMIN).0, 200);
}
