//! docs/specs/metadata-on-state AC-38, AC-39: three voters in three zones
//! with `serverless.state.shards.backend` = `group` keep their shards'
//! registers on the state group: a stock create makes an `ebs` index, a
//! refreshed write leaves no commit register, shard head or bucket manifest
//! in the bucket, the doc is found by search, and restarted processes find
//! it again from the group. `hybrid`, turning the `ebs` switch off and a
//! restore are refused.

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
    let copies = root
        .with_extension(format!("copies-{id}"))
        .display()
        .to_string();
    let zone = ["a", "b", "c"][ports.iter().position(|p| *p == port).unwrap_or(0) % 3];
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
        "OSS_LOCAL_COPY_DIR" => Some(copies.clone()),
        "OSS_LOCAL_COPY_BYTES" => Some("16777216".to_owned()),
        "OSS_LOCAL_COPY_MAX_EXTENTS" => Some("1000".to_owned()),
        // The members a create checks are set by the dead-log pass.
        "OSS_JANITOR_EVERY_MS" => Some("200".to_owned()),
        "OSS_NODE_ID" => Some(id.clone()),
        "OSS_NODE_ATTR_ZONE" => Some(zone.to_owned()),
        "OSS_CLUSTER_SETTINGS_POLL_MS" => Some("100".to_owned()),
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

/// The three voters at `ports`, started together (each waits for a
/// quorum), with only the sandbox's disk check turned off first (its
/// temporary disk can be past the watermarks). `Err` when another process
/// held one of the ports: they are picked free and bound later, and a test
/// running in parallel can take one in between. Any other failure panics.
fn three(root: &Path, ports: &[u16]) -> Result<Vec<Node>, String> {
    let first = lookup(root, ("n1", ports[0]), ports);
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    oss_node::boot::persisted::register(&first)
        .expect("the register opens")
        .update(
            &[
                (
                    "cluster.routing.allocation.disk.threshold_enabled",
                    Some("false"),
                ),
                // Copy confirmations and the quorum write log are not
                // written: a cluster where every index is `ebs` starts with
                // them on and stores them (docs/specs/metadata-on-state AC-55).
            ],
            &mut buf,
        )
        .expect("takes the settings");
    let started: Vec<_> = (0..3)
        .map(|i| {
            let (root, ports) = (root.to_owned(), ports.to_vec());
            std::thread::spawn(move || {
                let id = format!("n{}", i + 1);
                let config = seed::node_config(lookup(&root, (&id, ports[i]), &ports));
                start(&config).map_err(|e| format!("{e:?}"))
            })
        })
        .collect();
    let started: Vec<_> = started.into_iter().map(|t| t.join().unwrap()).collect();
    if let Some(Err(taken)) = started.iter().find(|r| {
        r.as_ref()
            .is_err_and(|e| e.contains("Address already in use"))
    }) {
        return Err(taken.clone());
    }
    Ok(started
        .into_iter()
        .map(|r| r.unwrap_or_else(|e| panic!("starts: {e}")))
        .collect())
}

/// Three new voters on free ports, over a store under `dir`: on ports taken
/// in between, again on other ports over a new store (the voters' addresses
/// are part of the group).
fn three_new(dir: &Path) -> (Vec<Node>, Vec<u16>, std::path::PathBuf) {
    let mut last = String::new();
    for attempt in 0..5 {
        let root = dir.join(format!("store-{attempt}"));
        let ports: Vec<u16> = (0..3).map(|_| free_port()).collect();
        match three(&root, &ports) {
            Ok(nodes) => return (nodes, ports, root),
            Err(taken) => last = taken,
        }
    }
    panic!("no three free ports in 5 tries: {last}");
}

/// The same three voters started again: a port another process took since
/// is waited for, up to 30 seconds.
fn three_again(root: &Path, ports: &[u16]) -> Vec<Node> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match three(root, ports) {
            Ok(nodes) => return nodes,
            Err(taken) => {
                assert!(
                    Instant::now() < deadline,
                    "a voter's port stays taken: {taken}"
                );
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }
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
fn three_voters_keep_their_shards_registers_on_the_group_and_find_them_again() {
    let dir = TempDir::new("shards-on-group");
    let (nodes, ports, root) = three_new(dir.path());
    let n = &nodes[0];
    let stored = until(n, "GET", "/_cluster/settings?flat_settings=true", "", 200);
    assert!(
        stored.contains(r#""serverless.storage.ebs.enabled":"true""#),
        "the first start stores the switch on: {stored}"
    );
    for key in [
        "serverless.copies.holder.enabled",
        "serverless.wal.node_log.quorum.replica.enabled",
        "serverless.wal.node_log.quorum.enabled",
    ] {
        assert!(
            stored.contains(&format!(r#""{key}":"true""#)),
            "the first start stores {key} on: {stored}"
        );
    }
    until(n, "PUT", "/logs", "{}", 200);
    let settings = until(n, "GET", "/logs/_settings", "", 200);
    assert!(
        settings.contains(r#""ebs""#),
        "a stock create is ebs: {settings}"
    );
    let hybrid = r#"{"settings":{"index.serverless.storage.mode":"hybrid"}}"#;
    let refused = until(n, "PUT", "/old", hybrid, 400);
    assert!(
        refused.contains("serverless.state.shards.backend"),
        "{refused}"
    );
    let off = r#"{"persistent":{"serverless.storage.ebs.enabled":false}}"#;
    let refused = until(n, "PUT", "/_cluster/settings", off, 400);
    assert!(refused.contains("cannot be turned off"), "{refused}");
    let quorum_off = r#"{"persistent":{"serverless.wal.node_log.quorum.enabled":null}}"#;
    let refused = until(n, "PUT", "/_cluster/settings", quorum_off, 400);
    assert!(refused.contains("cannot be turned off"), "{refused}");
    let refused = until(n, "POST", "/_snapshot/r/s/_restore", "{}", 501);
    assert!(
        refused.contains("unsupported_operation_exception")
            && refused.contains("serverless.state.shards.backend"),
        "{refused}"
    );
    // A template naming hybrid is refused; server-made creates are ebs.
    let template = r#"{"index_patterns":["h-*"],"template":{"settings":{"index.serverless.storage.mode":"hybrid"}}}"#;
    until(n, "PUT", "/_index_template/h", template, 200);
    let refused = until(n, "PUT", "/h-1", "{}", 400);
    assert!(refused.contains("template"), "{refused}");
    let streams = r#"{"index_patterns":["ds-*"],"data_stream":{}}"#;
    until(n, "PUT", "/_index_template/ds", streams, 200);
    until(n, "PUT", "/_data_stream/ds-a", "", 200);
    let backing = until(n, "GET", "/.ds-ds-a-000001/_settings", "", 200);
    assert!(
        backing.contains(r#""ebs""#),
        "a backing index is ebs: {backing}"
    );
    until(n, "PUT", "/auto/_doc/1", r#"{"n":1}"#, 201);
    let auto = until(n, "GET", "/auto/_settings", "", 200);
    assert!(
        auto.contains(r#""ebs""#),
        "an auto-created index is ebs: {auto}"
    );
    until(
        &nodes[1],
        "PUT",
        "/logs/_doc/1?refresh=true",
        r#"{"n":1}"#,
        201,
    );
    let hits = until(
        &nodes[1],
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
    drop(nodes);

    let again = three_again(&root, &ports);
    let got = until(&again[2], "GET", "/logs/_doc/1", "", 200);
    assert!(got.contains(r#""found":true"#), "{got}");
    // The first write after a full restart: its writer's peers have their
    // replicas open before other nodes' lease views say so, and are asked.
    let restarted = Instant::now();
    until(
        &again[0],
        "PUT",
        "/logs/_doc/2?refresh=true",
        r#"{"n":2}"#,
        201,
    );
    assert!(
        restarted.elapsed() < Duration::from_secs(15),
        "first write after a restart took {:?}",
        restarted.elapsed()
    );
    let hits = until(
        &again[0],
        "POST",
        "/logs/_search",
        r#"{"query":{"match_all":{}}}"#,
        200,
    );
    assert!(hits.contains(r#""_id":"2""#), "{hits}");
    assert!(shard_registers(&root).is_empty());
}
