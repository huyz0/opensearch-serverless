//! docs/specs/ebs-node-gc AC-1 and AC-12: a booted holder that stays up
//! lets go of a deleted index's copies and takes its record line off at
//! its next GC pass, and node stats show the pass.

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

fn seed(root: &Path) {
    let store: Arc<dyn oss_blob::BlobStore> = Arc::new(FsStore::new(root).unwrap());
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    oss_meta::ClusterConfig::new(store, "")
        .unwrap()
        .update(
            &[
                ("serverless.copies.holder.enabled", Some("true")),
                (
                    "cluster.routing.allocation.disk.threshold_enabled",
                    Some("false"),
                ),
                ("serverless.copies.publish_gate", Some("enforce")),
                ("serverless.copies.min", Some("2")),
                ("serverless.copies.min_zones", Some("1")),
                ("serverless.copies.confirm_timeout_millis", Some("2000")),
                // Read as the shortest interval, ten seconds.
                ("serverless.copies.gc.interval_millis", Some("1")),
            ],
            &mut buf,
        )
        .unwrap();
}

fn pins(copies: &Path) -> bool {
    std::fs::read_dir(copies.join("pins.v2")).is_ok_and(|dir| {
        dir.flatten()
            .any(|e| e.metadata().is_ok_and(|m| m.is_file() && m.len() > 0))
    })
}

fn recorded(root: &Path, id: &str) -> Vec<String> {
    let state = BlobState::new(Arc::new(FsStore::new(root).unwrap()));
    let mut found = Vec::new();
    Holdings::read(&state, "", id, &mut |s| found.push(s.to_owned())).unwrap();
    found
}

fn until(secs: u64, mut what: impl FnMut() -> bool) -> bool {
    let end = Instant::now()
        .checked_add(Duration::from_secs(secs))
        .unwrap();
    while Instant::now() <= end {
        if what() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

// docs/specs/ebs-node-gc AC-1 and AC-12
#[test]
fn a_running_holder_lets_a_deleted_indexs_copies_go_at_its_next_pass() {
    let dir = TempDir::new("ebs-node-gc-boot");
    let root = dir.path().join("store");
    std::fs::create_dir_all(&root).unwrap();
    seed(&root);
    let copies: Vec<_> = (1..=2)
        .map(|n| dir.path().join(format!("copies-{n}")))
        .collect();
    let nodes = [node("n1", &root, &copies[0]), node("n2", &root, &copies[1])];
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
    assert_eq!(recorded(&root, id).len(), 1);
    let deleted = support::request(nodes[1 - holder].addr(), "DELETE", "/logs", None);
    assert_eq!(deleted.status, 200, "{}", deleted.text());
    assert!(
        until(40, || !pins(&copies[holder])
            && recorded(&root, id).is_empty()),
        "let go while running: pins {}, record {:?}",
        pins(&copies[holder]),
        recorded(&root, id)
    );
    let stats = support::request(
        nodes[holder].addr(),
        "GET",
        "/_nodes/_local/stats/serverless_copies",
        None,
    )
    .text();
    assert!(stats.contains(r#""gc":{"passes":"#), "{stats}");
    assert!(stats.contains(r#""released":1,"#), "{stats}");
    assert!(stats.contains(r#""lines_removed":1,"#), "{stats}");
}
