//! docs/specs/metadata-on-state AC-29: a lone voter with
//! `serverless.state.membership.backend` = `group` starts cold with its
//! leases on the state group, none in the bucket, and starts again from
//! them: its replica runs before its lease is read, and the restarted
//! process writes its log under a newer epoch than the first one did.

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
use oss_format::{lease_key, members_index_key};
use oss_node::boot::{Node, start};
use oss_testkit::TempDir;

/// The node's variables, on `root`, listening for peers on `port`.
fn lookup(root: &Path, port: u16) -> impl Fn(&str) -> Option<String> {
    let state = root.with_extension("state").display().to_string();
    let root = root.display().to_string();
    move |key: &str| match key {
        "serverless.state.dir" => Some(state.clone()),
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" => Some("127.0.0.1:0".to_owned()),
        "OSS_TRANSPORT_ADDR" => Some(format!("127.0.0.1:{port}")),
        "serverless.state.enabled" => Some("true".to_owned()),
        "serverless.state.voters" => Some(format!("1=n1@127.0.0.1:{port}")),
        "serverless.state.backend" => Some("group".to_owned()),
        "serverless.state.metadata.backend" | "serverless.state.membership.backend" => {
            Some("group".to_owned())
        }
        _ => None,
    }
}

fn node(root: &Path, port: u16) -> Node {
    start(&seed::node_config(lookup(root, port))).expect("starts")
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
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

/// The log epochs `n1` wrote under in the bucket.
fn epochs(root: &Path) -> Vec<u64> {
    let dir = root.join("nodelog").join("n1");
    let mut found: Vec<u64> = std::fs::read_dir(&dir)
        .map(|entries| {
            entries
                .filter_map(|e| {
                    e.ok()?
                        .file_name()
                        .to_str()?
                        .strip_prefix("e=")?
                        .parse()
                        .ok()
                })
                .collect()
        })
        .unwrap_or_default();
    found.sort_unstable();
    found
}

#[test]
fn a_lone_voter_keeps_its_leases_on_the_group_and_starts_again_from_them() {
    let dir = TempDir::new("leases-on-group");
    let root = dir.path().join("store");
    let port = free_port();
    let n = node(&root, port);
    until(&n, "PUT", "/logs", "{}", 200);
    until(&n, "PUT", "/logs/_doc/1?refresh=true", r#"{"n":1}"#, 201);
    // Neither the lease nor the members index is in the bucket.
    assert!(!register_in(&root, &lease_key("", "n1").unwrap()));
    assert!(!register_in(&root, &members_index_key("").unwrap()));
    let first = epochs(&root);
    assert!(!first.is_empty(), "the first process wrote no log");
    drop(n);

    let again = node(&root, port);
    let got = until(&again, "GET", "/logs/_doc/1", "", 200);
    assert!(got.contains(r#""found":true"#), "{got}");
    until(
        &again,
        "PUT",
        "/logs/_doc/2?refresh=true",
        r#"{"n":2}"#,
        201,
    );
    let after = epochs(&root);
    let newest = after.last().copied().unwrap_or_default();
    assert!(
        first.iter().all(|e| *e < newest),
        "the restart reused an epoch: {first:?} then {after:?}"
    );
    assert!(!register_in(&root, &lease_key("", "n1").unwrap()));
}
