//! docs/specs/serverless-clusters AC-43: once a slot is frozen moving to
//! it, the target copies an alias of the span from the source's store, as
//! the source published it, and after the flip serves it.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use oss_testkit::TempDir;

use crate::replication_follow::{boot, call, json};
use crate::serverless_clusters_arrive::synced;

fn maps(nodes: [&oss_node::boot::Node; 2], origins: &str, slots: &str) {
    for (node, this) in nodes.into_iter().zip(["a", "b"]) {
        crate::serverless_clusters_forward::map(node, this, origins, slots);
    }
}

fn ok(node: &oss_node::boot::Node, method: &str, path: &str, body: Option<&str>) -> String {
    let r = call(node, method, path, body);
    assert!(r.status == 200 || r.status == 201, "{path}: {}", r.text());
    r.text()
}

// AC-43
#[test]
fn a_target_carries_an_alias_of_the_span_and_serves_it_after_the_flip() {
    let (dir_a, dir_b) = (TempDir::new("carry-a"), TempDir::new("carry-b"));
    let roots = dir_a.path().display().to_string();
    let a = boot(dir_a.path(), &[("OSS_NODE_ID", "na")]);
    let b = boot(
        dir_b.path(),
        &[
            ("OSS_NODE_ID", "nb"),
            ("OSS_REPLICATION_REMOTE_ROOTS", roots.as_str()),
        ],
    );
    let remote = format!(
        r#"{{"persistent":{{"cluster.remote.src.store.type":"fs","cluster.remote.src.store.root":"{roots}"}}}}"#
    );
    ok(&b, "PUT", "/_cluster/settings", Some(&remote));
    let origins = format!("a=http://{},b=http://{}", a.addr(), b.addr());
    maps([&a, &b], &origins, "1;_;0-16383=a");
    ok(&a, "PUT", "/tenant-42_x", None);
    ok(&a, "PUT", "/tenant-42_gone", None);
    let actions = r#"{"actions":[
        {"add":{"index":"tenant-42_x","alias":"tenant-42_all","is_write_index":true}},
        {"add":{"index":"tenant-42_x","alias":"tenant-42_two"}},
        {"add":{"index":"tenant-42_gone","alias":"tenant-42_stale"}}]}"#;
    ok(&a, "POST", "/_aliases", Some(actions));
    // An alias keeps naming its last index once that is deleted.
    ok(&a, "DELETE", "/tenant-42_gone", None);
    ok(
        &a,
        "POST",
        "/tenant-42_all/_doc/d1?refresh=true",
        Some(r#"{"n":1}"#),
    );

    let carry = |name: &str| {
        let path = format!("/_serverless/slot_moves/_carry?name={name}&remote=src");
        call(&b, "POST", &path, None)
    };
    maps([&a, &b], &origins, "2;_;0-5000=a>b;5001-16383=a");
    ok(
        &b,
        "POST",
        "/_serverless/slot_moves/_follow?index=tenant-42_x&remote=src",
        None,
    );
    synced(dir_b.path());
    // Moving, not frozen: nothing is carried.
    let r = carry("tenant-42_all");
    assert_eq!(r.status, 409, "{}", r.text());

    maps([&a, &b], &origins, "3;_;0-5000=a>b!;5001-16383=a");
    ok(
        &a,
        "POST",
        "/_serverless/slot_moves/_seal?index=tenant-42_x",
        None,
    );
    ok(
        &b,
        "POST",
        "/_serverless/slot_moves/_land?index=tenant-42_x",
        None,
    );
    let r = carry("tenant-42_all");
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(json(&r)["carried"], true, "{}", r.text());
    // Asked again, answered as it stands.
    let r = carry("tenant-42_all");
    assert_eq!(json(&r)["carried"], true, "{}", r.text());
    // An alias whose only member is gone carries nothing.
    let r = carry("tenant-42_stale");
    assert_eq!(json(&r)["carried"], false, "{}", r.text());
    // An index, or a name the source does not hold, is not carried.
    assert_eq!(carry("tenant-42_x").status, 409);
    assert_eq!(carry("tenant-42_none").status, 404);
    // A drop deletes a carried alias, once.
    let drop = "/_serverless/slot_moves/_carry?name=tenant-42_two&drop=true";
    assert_eq!(json(&carry("tenant-42_two"))["carried"], true);
    let r = call(&b, "POST", drop, None);
    assert_eq!(json(&r)["dropped"], true, "{}", r.text());
    let r = call(&b, "POST", drop, None);
    assert_eq!(json(&r)["dropped"], false, "{}", r.text());

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis();
    let gained = now.saturating_sub(4_000_000);
    maps(
        [&a, &b],
        &origins,
        &format!("4;_;0-5000=b@{gained};5001-16383=a"),
    );
    // The target serves the alias, its write member kept, through either
    // cluster.
    ok(
        &b,
        "POST",
        "/tenant-42_all/_doc/d2?refresh=true",
        Some(r#"{"n":2}"#),
    );
    for node in [&a, &b] {
        let r = call(node, "GET", "/tenant-42_all/_count", None);
        assert_eq!(json(&r)["count"], 2, "{}", r.text());
    }
    let r = call(&b, "GET", "/_alias/tenant-42_all", None);
    assert_eq!(
        json(&r)["tenant-42_x"]["aliases"]["tenant-42_all"]["is_write_index"],
        true,
        "{}",
        r.text()
    );
}
