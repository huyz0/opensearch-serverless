//! docs/specs/metadata-on-state AC-38: a lone voter with
//! `serverless.state.shards.backend` = `group` keeps its shards' commit
//! registers on the state group: a refreshed write leaves no commit register
//! in the bucket, the doc is found by search, and a restarted process finds
//! it again from the group.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: deadlines a minute ahead; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

#[path = "support/seed.rs"]
mod seed;

#[path = "support/mod.rs"]
mod support;

use std::path::Path;
use std::time::{Duration, Instant};

use oss_node::boot::{Node, start};
use oss_testkit::TempDir;

/// Node `id` (a voter when `ports` lists it) on `root`, the voters at
/// `ports`, listening for peers on `port`.
fn lookup(
    root: &Path,
    (id, port): (&str, u16),
    ports: &[u16],
) -> impl Fn(&str) -> Option<String> + use<> {
    let voter = ports.contains(&port);
    let state = root.with_extension(id).display().to_string();
    let root = root.display().to_string();
    let voters: Vec<String> = ports
        .iter()
        .enumerate()
        .map(|(i, p)| format!("{}=n{}@127.0.0.1:{p}", i + 1, i + 1))
        .collect();
    let (voters, id) = (voters.join(","), id.to_owned());
    move |key: &str| match key {
        "serverless.state.dir" if voter => Some(state.clone()),
        "serverless.state.enabled" if voter => Some("true".to_owned()),
        "OSS_NODE_ID" => Some(id.clone()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" => Some("127.0.0.1:0".to_owned()),
        "OSS_TRANSPORT_ADDR" => Some(format!("127.0.0.1:{port}")),
        // A short lifetime: the epochs read's patience.
        "OSS_LEASE_TTL_MS" if !voter => Some("4000".to_owned()),
        "serverless.state.voters" => Some(voters.clone()),
        "serverless.state.backend" => Some("group".to_owned()),
        "serverless.state.metadata.backend"
        | "serverless.state.membership.backend"
        | "serverless.state.shards.backend" => Some("group".to_owned()),
        _ => None,
    }
}

fn node(root: &Path, port: u16) -> Node {
    start(&seed::node_config(lookup(root, ("n1", port), &[port]))).expect("starts")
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

/// Every shard register under the bucket's root: a commit register (a
/// shard's `manifest`), a shard head under `shards/` (index templates
/// share that prefix) or a bucket manifest under `buckets/`.
fn shard_registers(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut dirs = vec![root.to_owned()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                let rel = path.strip_prefix(root).unwrap_or(&path);
                let manifest = rel.file_name().and_then(|n| n.to_str()) == Some("manifest");
                let head = rel.starts_with("shards") && !rel.starts_with("shards/templates");
                if manifest || head || rel.starts_with("buckets") {
                    found.push(rel.display().to_string());
                }
            }
        }
    }
    found
}

#[test]
fn a_lone_voter_keeps_its_commits_on_the_group_and_finds_them_again() {
    let dir = TempDir::new("shards-on-group");
    let root = dir.path().join("store");
    let port = free_port();
    let n = node(&root, port);
    until(&n, "PUT", "/logs", "{}", 200);
    until(&n, "PUT", "/logs/_doc/1?refresh=true", r#"{"n":1}"#, 201);
    let hits = until(
        &n,
        "POST",
        "/logs/_search",
        r#"{"query":{"match_all":{}}}"#,
        200,
    );
    assert!(hits.contains(r#""_id":"1""#), "{hits}");
    assert!(
        shard_registers(&root).is_empty(),
        "shard registers in the bucket: {:?}",
        shard_registers(&root)
    );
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
    let hits = until(
        &again,
        "POST",
        "/logs/_search",
        r#"{"query":{"match_all":{}}}"#,
        200,
    );
    assert!(hits.contains(r#""_id":"2""#), "{hits}");
    assert!(shard_registers(&root).is_empty());
}
