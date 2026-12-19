//! docs/specs/metadata-on-state AC-30: a lone voter with
//! `serverless.state.membership.backend` = `group` starts cold with its
//! leases on the state group, none in the bucket, and starts again from
//! them: its replica runs before its lease is read, and the restarted
//! process writes its log under a newer epoch than the first one did.
//! Three voters start together, cold and again; a node that cannot reach
//! a quorum is refused at its deadline without writing its log.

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
        "serverless.state.metadata.backend" | "serverless.state.membership.backend" => {
            Some("group".to_owned())
        }
        _ => None,
    }
}

fn node(root: &Path, port: u16) -> Node {
    start(&seed::node_config(lookup(root, ("n1", port), &[port]))).expect("starts")
}

/// The three voters at `ports`, started together: each waits for a quorum.
fn three(root: &Path, ports: &[u16]) -> Vec<Node> {
    let started: Vec<_> = (0..3)
        .map(|i| {
            let (root, ports) = (root.to_owned(), ports.to_vec());
            std::thread::spawn(move || {
                let id = format!("n{}", i + 1);
                let config = seed::node_config(lookup(&root, (&id, ports[i]), &ports));
                start(&config).expect("starts")
            })
        })
        .collect();
    started.into_iter().map(|t| t.join().unwrap()).collect()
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
    epochs_of(root, "n1")
}

fn epochs_of(root: &Path, id: &str) -> Vec<u64> {
    let dir = root.join("nodelog").join(id);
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
    // The lease is released before the replica stops, with no wait on a
    // group that could not answer.
    let stopping = Instant::now();
    drop(n);
    assert!(
        stopping.elapsed() < Duration::from_secs(3),
        "{:?}",
        stopping.elapsed()
    );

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

#[test]
fn three_voters_start_together_cold_and_again() {
    let dir = TempDir::new("leases-on-group-three");
    let root = dir.path().join("store");
    let ports: Vec<u16> = (0..3).map(|_| free_port()).collect();
    let nodes = three(&root, &ports);
    until(&nodes[0], "PUT", "/logs", "{}", 200);
    until(
        &nodes[1],
        "PUT",
        "/logs/_doc/1?refresh=true",
        r#"{"n":1}"#,
        201,
    );
    assert!(!register_in(&root, &members_index_key("").unwrap()));
    drop(nodes);

    let again = three(&root, &ports);
    let got = until(&again[2], "GET", "/logs/_doc/1", "", 200);
    assert!(got.contains(r#""found":true"#), "{got}");
    assert!(!register_in(&root, &lease_key("", "n1").unwrap()));
}

#[test]
fn a_node_with_no_quorum_is_refused_at_its_deadline_without_writing_its_log() {
    let dir = TempDir::new("leases-on-group-no-quorum");
    let root = dir.path().join("store");
    // The only voter is listed at a port no one listens on.
    let (voter, port) = (free_port(), free_port());
    let config = seed::node_config(lookup(&root, ("n2", port), &[voter]));
    let started = Instant::now();
    let Err(refused) = start(&config) else {
        panic!("a node with no quorum started");
    };
    assert!(
        refused.to_string().contains("could not be read"),
        "{refused}"
    );
    assert!(
        started.elapsed() >= Duration::from_secs(4),
        "before its deadline"
    );
    assert!(epochs_of(&root, "n2").is_empty(), "it wrote its log");
}
