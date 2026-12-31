//! docs/specs/serverless-clusters, slot moves: the target follows an index
//! of a slot moving to it, and once the source sealed it, lands its last
//! commit and takes it, so after the flip it serves every document the
//! source acknowledged.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use oss_testkit::TempDir;

use crate::replication_follow::{boot, call, json};
use crate::support::Reply;

fn post(node: &oss_node::boot::Node, target: &str) -> Reply {
    call(node, "POST", target, None)
}

fn kind(reply: &Reply) -> String {
    json(reply)["error"]["type"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

fn maps(nodes: [&oss_node::boot::Node; 2], origins: &str, slots: &str) {
    for (node, this) in nodes.into_iter().zip(["a", "b"]) {
        crate::serverless_clusters_forward::map(node, this, origins, slots);
    }
}

fn write(node: &oss_node::boot::Node, from: u32, to: u32) {
    let mut bulk = String::new();
    for n in from..to {
        bulk.push_str(&format!(
            "{{\"index\":{{\"_index\":\"tenant-42_x\",\"_id\":\"d{n}\"}}}}\n{{\"n\":{n}}}\n"
        ));
    }
    let r = call(node, "POST", "/_bulk?refresh=true", Some(&bulk));
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(json(&r)["errors"], false, "{}", r.text());
}

// AC-32, AC-33
#[test]
fn a_target_lands_a_sealed_index_and_serves_it_after_the_flip() {
    let (dir_a, dir_b) = (TempDir::new("arrive-a"), TempDir::new("arrive-b"));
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
    let r = call(&b, "PUT", "/_cluster/settings", Some(&remote));
    assert_eq!(r.status, 200, "{}", r.text());
    let origins = format!("a=http://{},b=http://{}", a.addr(), b.addr());
    maps([&a, &b], &origins, "1;_;0-16383=a");
    let r = call(
        &a,
        "PUT",
        "/tenant-42_x",
        Some(r#"{"settings":{"number_of_shards":2},"mappings":{"properties":{"n":{"type":"integer"}}}}"#),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    write(&a, 0, 20);

    let follow = "/_serverless/slot_moves/_follow?index=tenant-42_x&remote=src";
    let land = "/_serverless/slot_moves/_land?index=tenant-42_x";
    // Not moving here: no follow.
    let r = post(&b, follow);
    assert_eq!(r.status, 409, "{}", r.text());

    maps([&a, &b], &origins, "2;_;0-5000=a>b;5001-16383=a");
    let r = post(&b, follow);
    assert_eq!(r.status, 200, "{}", r.text());
    // Other names of the moving slot are still not created.
    let r = call(&a, "PUT", "/tenant-42_y", None);
    assert_eq!(r.status, 503, "{}", r.text());
    // The source writes on while the move is not frozen.
    write(&a, 20, 25);
    // Not frozen: no land.
    let r = post(&b, land);
    assert_eq!(r.status, 409, "{}", r.text());

    maps([&a, &b], &origins, "3;_;0-5000=a>b!;5001-16383=a");
    let r = post(&b, land);
    assert_eq!(r.status, 503, "{}", r.text());
    assert_eq!(kind(&r), "serverless_slot_unsealed_exception", "{}", r.text());
    let r = post(&a, "/_serverless/slot_moves/_seal?index=tenant-42_x");
    assert_eq!(r.status, 200, "{}", r.text());
    let r = post(&b, land);
    assert_eq!(r.status, 200, "{}", r.text());

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis();
    maps([&a, &b], &origins, &format!("4;_;0-5000=b@{now};5001-16383=a"));
    for node in [&a, &b] {
        let r = call(node, "GET", "/tenant-42_x/_count", None);
        assert_eq!(r.status, 200, "{}", r.text());
        assert_eq!(json(&r)["count"], 25, "{}", r.text());
    }
    let r = call(
        &b,
        "PUT",
        "/tenant-42_x/_doc/late?refresh=true",
        Some(r#"{"n":99}"#),
    );
    assert!(r.status == 200 || r.status == 201, "{}", r.text());
    let r = call(&a, "GET", "/tenant-42_x/_count", None);
    assert_eq!(json(&r)["count"], 26, "{}", r.text());
}
