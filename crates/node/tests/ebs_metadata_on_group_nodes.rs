//! docs/specs/metadata-on-state AC-26: two booted nodes keep their catalog
//! on one state group, a node that is not a voter included. An index one
//! node creates is written and searched through the other, and an index
//! one deletes is gone on the other long before the index cache's window
//! ends: the cache follows the group's change feed, not only its stripes.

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
use oss_format::descriptor_key;
use oss_node::boot::{Node, start};
use oss_testkit::TempDir;

/// A cached index is trusted this long without the feed: far past the
/// test's deadline for seeing a delete.
const WINDOW_MILLIS: &str = "120000";

fn node(id: &'static str, root: &Path, copies: &Path) -> Node {
    let (root, copies) = (root.display().to_string(), copies.display().to_string());
    let lookup = move |key: &str| match key {
        "OSS_NODE_ID" => Some(id.to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".to_owned()),
        "OSS_LOCAL_COPY_DIR" => Some(copies.clone()),
        "OSS_LOCAL_COPY_BYTES" => Some("16777216".to_owned()),
        "OSS_LOCAL_COPY_MAX_EXTENTS" => Some("1000".to_owned()),
        "OSS_INDEX_CONFIRM_MS" => Some(WINDOW_MILLIS.to_owned()),
        // Only n1 is a voter; n2 is a client of the group.
        "serverless.state.enabled" if id == "n1" => Some("true".to_owned()),
        "serverless.state.voters" => Some("1=n1".to_owned()),
        "serverless.state.backend" => Some("group".to_owned()),
        "serverless.state.metadata.backend" => Some("group".to_owned()),
        _ => None,
    };
    start(&seed::node_config(lookup)).expect("starts")
}

fn until(node: &Node, method: &str, path: &str, body: &str, want: u16, within: Duration) -> String {
    let deadline = Instant::now() + within;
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

#[test]
fn two_nodes_share_a_catalog_on_the_group_and_see_each_others_changes() {
    let minute = Duration::from_secs(60);
    let dir = TempDir::new("metadata-on-group-nodes");
    let root = dir.path().join("store");
    let n1 = node("n1", &root, &dir.path().join("copies-1"));
    let n2 = node("n2", &root, &dir.path().join("copies-2"));
    until(&n1, "PUT", "/logs", "{}", 200, minute);
    until(
        &n2,
        "PUT",
        "/logs/_doc/1?refresh=true",
        r#"{"n":1}"#,
        201,
        minute,
    );
    let found = until(&n2, "POST", "/logs/_search", "{}", 200, minute);
    assert!(found.contains(r#""_id":"1""#), "{found}");
    let got = until(&n1, "GET", "/logs/_doc/1", "", 200, minute);
    assert!(got.contains(r#""found":true"#), "{got}");
    let bucket = FsStore::new(&root).unwrap();
    let key = descriptor_key("", "logs").unwrap();
    assert!(
        bucket
            .read_register(&key, &mut vec![0u8; 1 << 20])
            .unwrap()
            .is_none()
    );
    // n1 holds the index in its cache; n2 deletes it. Without the feed n1
    // would trust its copy for the whole window.
    until(&n2, "DELETE", "/logs", "", 200, minute);
    let gone = until(&n1, "GET", "/logs/_doc/1", "", 404, Duration::from_secs(30));
    assert!(gone.contains("index_not_found_exception"), "{gone}");
}
