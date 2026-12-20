//! docs/specs/metadata-on-state AC-24 and AC-25: a booted node with
//! `serverless.state.metadata.backend` = `group` keeps its catalog on the
//! state group and its commits in the bucket, records the cluster's backend
//! in the bucket's cluster settings register, hides that record from the
//! settings API and refuses an update of it; a node set to the blob backend
//! then refuses to start on that bucket.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: deadlines a minute ahead; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

#[path = "support/seed.rs"]
mod seed;

#[path = "support/mod.rs"]
mod support;

use std::path::Path;
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, FsStore};
use oss_format::{ShardRef, descriptor_key};
use oss_node::boot::{Node, persisted, start};
use oss_testkit::TempDir;

/// The node's variables, on `root`, with the catalog on the group or not.
fn lookup(root: &Path, copies: &Path, catalog_on_group: bool) -> impl Fn(&str) -> Option<String> {
    let (root, copies) = (root.display().to_string(), copies.display().to_string());
    move |key: &str| match key {
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".to_owned()),
        "OSS_LOCAL_COPY_DIR" => Some(copies.clone()),
        "OSS_LOCAL_COPY_BYTES" => Some("16777216".to_owned()),
        "OSS_LOCAL_COPY_MAX_EXTENTS" => Some("1000".to_owned()),
        "serverless.state.enabled" => Some("true".to_owned()),
        "serverless.state.voters" => Some("1=n1".to_owned()),
        "serverless.state.backend" => Some("group".to_owned()),
        "serverless.state.metadata.backend" if catalog_on_group => Some("group".to_owned()),
        _ => None,
    }
}

fn node(root: &Path, copies: &Path) -> Node {
    start(&seed::node_config(lookup(root, copies, true))).expect("starts")
}

fn until(node: &Node, method: &str, path: &str, body: &str, want: u16) -> String {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let r = support::request(node.addr(), method, path, Some(body.as_bytes()));
        if r.status == want {
            return r.text();
        }
        assert!(
            Instant::now() < deadline,
            "{method} {path}: {} {}",
            r.status,
            r.text()
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn register_in(root: &Path, key: &str) -> bool {
    FsStore::new(root)
        .unwrap()
        .read_register(key, &mut vec![0u8; 1 << 20])
        .unwrap()
        .is_some()
}

#[test]
fn a_catalog_on_the_group_stays_out_of_the_bucket_and_a_blob_node_is_refused() {
    let dir = TempDir::new("metadata-on-group");
    let (root, copies) = (dir.path().join("store"), dir.path().join("copies"));
    let n = node(&root, &copies);
    until(&n, "PUT", "/logs", "{}", 200);
    until(&n, "PUT", "/logs/_doc/1?refresh=true", r#"{"n":1}"#, 201);
    let found = until(&n, "POST", "/logs/_search", "{}", 200);
    assert!(found.contains(r#""_id":"1""#), "{found}");
    // The descriptor is on the group; the commit is in the bucket.
    assert!(!register_in(&root, &descriptor_key("", "logs").unwrap()));
    let uuid = {
        let got = until(&n, "GET", "/logs/_settings", "", 200);
        let v: serde_json::Value = serde_json::from_str(&got).unwrap();
        v["logs"]["settings"]["index"]["uuid"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let commit = ShardRef {
        index: "logs",
        uuid: &uuid,
        shard: 0,
    }
    .manifest_key("")
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !register_in(&root, &commit) {
        assert!(Instant::now() < deadline, "no commit in the bucket");
        std::thread::sleep(Duration::from_millis(100));
    }
    // The record is the cluster's own: not shown, not set.
    let shown = until(&n, "GET", "/_cluster/settings", "", 200);
    assert!(!shown.contains("metadata.formed"), "{shown}");
    for value in ["\"blob\"", "null"] {
        let body = format!(r#"{{"persistent":{{"serverless.state.metadata.formed":{value}}}}}"#);
        let refused =
            support::request(n.addr(), "PUT", "/_cluster/settings", Some(body.as_bytes()));
        assert_eq!(refused.status, 400, "{}", refused.text());
    }
    drop(n);
    // A node on the blob backend would keep a second catalog: it refuses.
    let refused = persisted::node_config(lookup(&root, &copies, false)).unwrap_err();
    assert!(
        refused.contains("serverless.state.metadata.backend"),
        "{refused}"
    );
    // The same backend starts again and finds the index on the group. A
    // restarted node holds no shard until a write or a realtime read opens
    // it, and a search before that is refused as behind on either backend.
    let again = node(&root, &copies);
    let got = until(&again, "GET", "/logs/_doc/1", "", 200);
    assert!(got.contains(r#""found":true"#), "{got}");
    let found = until(&again, "POST", "/logs/_search", "{}", 200);
    assert!(found.contains(r#""_id":"1""#), "{found}");
}
