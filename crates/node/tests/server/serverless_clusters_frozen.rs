//! docs/specs/serverless-clusters, slot moves: an index whose slot is
//! frozen moving away refuses catalog changes by the map, and once sealed
//! by its own record, so a node whose map is behind is refused too.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use oss_testkit::TempDir;

use crate::serverless_clusters_forward::{boot, map, send};

fn kind(text: &str) -> String {
    let v: serde_json::Value = serde_json::from_str(text).unwrap_or_else(|e| panic!("{e}: {text}"));
    v["error"]["type"].as_str().unwrap_or_default().to_owned()
}

/// Every catalog change of `tenant-42_x` this test makes, each answered
/// `503` of `kind`.
fn every_change_refused(node: &oss_node::boot::Node, kind_wanted: &str) {
    for (method, path, body) in [
        (
            "PUT",
            "/tenant-42_x/_settings",
            Some(r#"{"index":{"refresh_interval":"5s"}}"#),
        ),
        (
            "PUT",
            "/tenant-42_x/_mapping",
            Some(r#"{"properties":{"added":{"type":"keyword"}}}"#),
        ),
        ("PUT", "/tenant-42_x/_block/write", None),
        ("PUT", "/tenant-42_x/_alias/initech_all", None),
        ("DELETE", "/tenant-42_x/_alias/tenant-42_all", None),
        ("DELETE", "/tenant-42_x", None),
    ] {
        let (status, text) = send(node, method, path, body);
        assert_eq!(status, 503, "{method} {path}: {text}");
        assert_eq!(kind(&text), kind_wanted, "{method} {path}: {text}");
    }
}

// AC-31
#[test]
fn a_frozen_then_sealed_index_refuses_catalog_changes_until_lifted() {
    let dir = TempDir::new("moves-frozen");
    let a = boot(dir.path(), "na");
    let origins = format!("a=http://{},b=http://127.0.0.1:1", a.addr());
    map(&a, "a", &origins, "1;_;0-16383=a");
    for index in ["tenant-42_x", "initech_y"] {
        let (status, text) = send(&a, "PUT", &format!("/{index}"), None);
        assert_eq!(status, 200, "{text}");
    }
    for alias in [
        "/tenant-42_x/_alias/tenant-42_all",
        "/initech_y/_alias/initech_all",
    ] {
        let (status, text) = send(&a, "PUT", alias, None);
        assert_eq!(status, 200, "{text}");
    }
    // Users never set the seal's key.
    let (status, text) = send(
        &a,
        "PUT",
        "/initech_y/_settings",
        Some(r#"{"index.serverless.slot_sealed":"true"}"#),
    );
    assert_eq!(status, 400, "{text}");
    // Frozen moving away: the map refuses, the other slot changes on.
    map(&a, "a", &origins, "2;_;0-5000=a>b;5001-16383=a");
    map(&a, "a", &origins, "3;_;0-5000=a>b!;5001-16383=a");
    every_change_refused(&a, "serverless_slot_frozen");
    let (status, text) = send(
        &a,
        "PUT",
        "/initech_y/_settings",
        Some(r#"{"index":{"refresh_interval":"5s"}}"#),
    );
    assert_eq!(status, 200, "{text}");
    let seal = "/_serverless/slot_moves/_seal?index=tenant-42_x";
    let (status, text) = send(&a, "POST", seal, None);
    assert_eq!(status, 200, "{text}");
    // Thawed in this node's map, as a node whose map is behind sees it:
    // the record refuses.
    map(&a, "a", &origins, "4;_;0-5000=a>b;5001-16383=a");
    every_change_refused(&a, "serverless_slot_sealed");
    // Lifted: every change goes on.
    let (status, text) = send(&a, "POST", &format!("{seal}&lift=true"), None);
    assert_eq!(status, 200, "{text}");
    let (status, text) = send(
        &a,
        "PUT",
        "/tenant-42_x/_settings",
        Some(r#"{"index":{"refresh_interval":"5s"}}"#),
    );
    assert_eq!(status, 200, "{text}");
    // Deletes wait for the move's end, frozen or not.
    for target in ["/tenant-42_x/_alias/tenant-42_all", "/tenant-42_x"] {
        let (status, text) = send(&a, "DELETE", target, None);
        assert_eq!(status, 503, "{text}");
        assert!(text.contains("serverless_slot_frozen"), "{text}");
    }
    map(&a, "a", &origins, "5;_;0-16383=a");
    let (status, text) = send(&a, "DELETE", "/tenant-42_x/_alias/tenant-42_all", None);
    assert_eq!(status, 200, "{text}");
    let (status, text) = send(&a, "DELETE", "/tenant-42_x", None);
    assert_eq!(status, 200, "{text}");
}
