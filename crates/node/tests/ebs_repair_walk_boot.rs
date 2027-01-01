//! docs/specs/ebs-repair-walk AC-9: with `serverless.copies.repair` at
//! `hybrid`, a booted holder is killed, a shard recorded only there is
//! copied to a live node after the grace, and the lost holder's record is
//! cleared.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
#![allow(clippy::disallowed_methods)]

#[path = "support/seed.rs"]
mod seed;

#[path = "support/mod.rs"]
mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::FsStore;
use oss_blob::state::BlobState;
use oss_cluster::holdings::Holdings;
use oss_cluster::holdings::pending::PendingRepairs;
use oss_node::boot::{Node, start};
use oss_testkit::TempDir;

fn node(id: &str, root: &Path, copies: &Path) -> Node {
    let (root, copies) = (root.display().to_string(), copies.display().to_string());
    let lookup = |key: &str| {
        Some(
            match key {
                "OSS_NODE_ID" => id,
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => &root,
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                "OSS_LOCAL_COPY_DIR" => &copies,
                "OSS_LOCAL_COPY_BYTES" => "16777216",
                "OSS_LOCAL_COPY_MAX_EXTENTS" => "1000",
                "OSS_REFRESH_VISIBILITY" => "owner",
                "OSS_CLUSTER_SETTINGS_POLL_MS" => "100",
                _ => return None,
            }
            .to_owned(),
        )
    };
    let config = seed::node_config(lookup);
    start(&config).expect("starts")
}

/// The cluster's copy settings, in the register every node reads at start.
fn seed(root: &Path) {
    let store: Arc<dyn oss_blob::BlobStore> = Arc::new(FsStore::new(root).unwrap());
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    oss_meta::ClusterConfig::new(store, "")
        .unwrap()
        .update(
            &[
                ("serverless.copies.holder.enabled", Some("true")),
                // The host's own disk may be past stock's marks; placement
                // by disk class has tests of its own.
                (
                    "cluster.routing.allocation.disk.threshold_enabled",
                    Some("false"),
                ),
                ("serverless.copies.publish_gate", Some("enforce")),
                ("serverless.copies.min", Some("2")),
                ("serverless.copies.min_zones", Some("1")),
                ("serverless.copies.confirm_timeout_millis", Some("2000")),
                ("serverless.copies.repair", Some("hybrid")),
                (
                    "cluster.routing.allocation.unassigned.node_left.delayed_timeout",
                    Some("1s"),
                ),
                ("serverless.lease.ttl_millis", Some("3000")),
            ],
            &mut buf,
        )
        .unwrap();
}

fn state(root: &Path) -> BlobState {
    BlobState::new(Arc::new(FsStore::new(root).unwrap()))
}

/// Whether the local copies under `copies` pin any shard.
fn pins(copies: &Path) -> bool {
    std::fs::read_dir(copies.join("pins.v2")).is_ok_and(|dir| {
        dir.flatten()
            .any(|e| e.metadata().is_ok_and(|m| m.is_file() && m.len() > 0))
    })
}

/// The lines node `id`'s holdings record holds.
fn recorded(root: &Path, id: &str) -> Vec<(String, Option<String>)> {
    let mut found = Vec::new();
    Holdings::read_lines(&state(root), "", id, &mut |s, i| {
        found.push((s.to_owned(), i.map(str::to_owned)));
    })
    .unwrap();
    found
}

/// The nodes the pending repairs register names.
fn pending(root: &Path) -> Vec<String> {
    let state = state(root);
    let (_, entries) = PendingRepairs::new(&state, "").unwrap().read().unwrap();
    entries.into_iter().map(|e| e.node_id).collect()
}

/// Asks `what` until it answers true, for at most `secs` seconds.
fn until(secs: u64, mut what: impl FnMut() -> bool) -> bool {
    let end = Instant::now()
        .checked_add(Duration::from_secs(secs))
        .expect("a near instant");
    loop {
        if what() {
            return true;
        }
        if Instant::now() > end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

// docs/specs/ebs-repair-walk AC-9
#[test]
fn a_lost_holders_shard_is_copied_to_a_live_node_before_its_record_is_cleared() {
    let dir = TempDir::new("ebs-repair-walk-boot");
    let root = dir.path().join("store");
    std::fs::create_dir_all(&root).unwrap();
    seed(&root);
    let copies: Vec<_> = (1..=3)
        .map(|n| dir.path().join(format!("copies-{n}")))
        .collect();
    let mut nodes = vec![node("n1", &root, &copies[0]), node("n2", &root, &copies[1])];
    let addr = nodes[0].addr();
    assert_eq!(support::request(addr, "PUT", "/logs", None).status, 200);
    // Refused (503, too few holders) while this node does not see enough
    // others live yet: asked again until it is taken.
    let mut put = String::new();
    assert!(
        until(30, || {
            let r = support::request(addr, "PUT", "/logs/_doc/1", Some(br#"{"n":1}"#));
            put = r.text();
            (200..300).contains(&r.status)
        }),
        "{put}"
    );
    let ok = r#"{"_shards":{"total":1,"successful":1,"failed":0}}"#;
    assert!(
        until(30, || support::request(
            addr,
            "POST",
            "/logs/_refresh",
            None
        )
        .text()
            == ok),
        "the refresh published once the other node kept a copy"
    );
    assert!(
        pins(&copies[0]) != pins(&copies[1]),
        "exactly one node holds"
    );
    let holder = usize::from(pins(&copies[1]));
    let (lost_id, live) = (["n1", "n2"][holder], 1 - holder);
    let lines = recorded(&root, lost_id);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(
        lines[0].1.as_deref(),
        Some("logs"),
        "the record names the index"
    );

    let third = node("n3", &root, &copies[2]);
    let live_addr = nodes[live].addr();
    // The third node is in every view before the holder goes.
    assert!(until(20, || {
        let nodes = support::request(live_addr, "GET", "/_cat/nodes?h=name", None).text();
        nodes.contains("n3")
    }));
    nodes.remove(holder).crash();
    let stats = || {
        let a = support::request(
            live_addr,
            "GET",
            "/_nodes/_local/stats/serverless_copies",
            None,
        );
        let b = support::request(
            third.addr(),
            "GET",
            "/_nodes/_local/stats/serverless_copies",
            None,
        );
        format!("{}\n{}", a.text(), b.text())
    };
    assert!(
        until(90, || recorded(&root, lost_id).is_empty()
            && pending(&root).is_empty()),
        "cleared: record {:?}, pending {:?}, stats {}",
        recorded(&root, lost_id),
        pending(&root),
        stats()
    );
    assert!(
        pins(&copies[live]) || pins(&copies[2]),
        "a live node keeps the shard now: {}",
        stats()
    );
    // A tick clears the record before it publishes its stats at its end,
    // so the counters are waited for.
    let mut seen = String::new();
    assert!(
        until(30, || {
            seen = stats();
            seen.contains(r#""walk":{"walks":"#) && seen.contains(r#""copied":1"#)
        }),
        "{seen}"
    );
    drop((nodes, third));
}

// docs/specs/ebs-repair-walk AC-7
#[test]
fn a_holder_restarted_after_its_index_was_deleted_lets_its_copies_go() {
    let dir = TempDir::new("ebs-deleted-boot");
    let root = dir.path().join("store");
    std::fs::create_dir_all(&root).unwrap();
    seed(&root);
    let copies: Vec<_> = (1..=2)
        .map(|n| dir.path().join(format!("copies-{n}")))
        .collect();
    let mut nodes = vec![node("n1", &root, &copies[0]), node("n2", &root, &copies[1])];
    let addr = nodes[0].addr();
    assert_eq!(support::request(addr, "PUT", "/logs", None).status, 200);
    // Refused (503, too few holders) while this node does not see enough
    // others live yet: asked again until it is taken.
    let mut put = String::new();
    assert!(
        until(30, || {
            let r = support::request(addr, "PUT", "/logs/_doc/1", Some(br#"{"n":1}"#));
            put = r.text();
            (200..300).contains(&r.status)
        }),
        "{put}"
    );
    let ok = r#"{"_shards":{"total":1,"successful":1,"failed":0}}"#;
    assert!(until(30, || {
        support::request(addr, "POST", "/logs/_refresh", None).text() == ok
    }));
    let holder = usize::from(pins(&copies[1]));
    assert!(pins(&copies[holder]));
    let id = ["n1", "n2"][holder];
    let other = nodes[1 - holder].addr();
    let deleted = support::request(other, "DELETE", "/logs", None);
    assert_eq!(deleted.status, 200, "{}", deleted.text());
    // Its GC reads the stripes again only an interval (5 minutes) after
    // its start.
    assert!(
        pins(&copies[holder]),
        "not yet heard of at a running holder"
    );
    drop(nodes.remove(holder));
    let again = node(id, &root, &copies[holder]);
    assert!(
        until(30, || !pins(&copies[holder])
            && recorded(&root, id).is_empty()),
        "let go at its start: pins {}, record {:?}",
        pins(&copies[holder]),
        recorded(&root, id)
    );
    drop((nodes, again));
}
