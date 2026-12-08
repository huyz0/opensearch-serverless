//! docs/specs/ebs-disk-weights AC-4: a booted holder measures its disk at
//! each settings read and says its class in its lease at the next renewal.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
#![allow(clippy::disallowed_methods)]

#[path = "support/mod.rs"]
mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, FsStore};
use oss_format::DiskClass;
use oss_node::boot::{Node, start};
use oss_testkit::TempDir;

fn node(root: &Path, copies: &Path) -> Node {
    let (root, copies) = (root.display().to_string(), copies.display().to_string());
    let lookup = |key: &str| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => &root,
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                "OSS_LOCAL_COPY_DIR" => &copies,
                "OSS_LOCAL_COPY_BYTES" => "16777216",
                "OSS_LOCAL_COPY_MAX_EXTENTS" => "1000",
                "OSS_CLUSTER_SETTINGS_POLL_MS" => "100",
                _ => return None,
            }
            .to_owned(),
        )
    };
    let (config, _) = oss_node::boot::persisted::node_config(lookup).expect("valid");
    start(&config).expect("starts")
}

/// Watermarks any disk with a little in use is past: flood at 0.1% used.
fn seed(root: &Path) {
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(root).unwrap());
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    oss_meta::ClusterConfig::new(store, "")
        .unwrap()
        .update(
            &[
                ("serverless.lease.ttl_millis", Some("3000")),
                (
                    "cluster.routing.allocation.disk.watermark.low",
                    Some("0.05%"),
                ),
                (
                    "cluster.routing.allocation.disk.watermark.high",
                    Some("0.08%"),
                ),
                (
                    "cluster.routing.allocation.disk.watermark.flood_stage",
                    Some("0.1%"),
                ),
            ],
            &mut buf,
        )
        .unwrap();
}

fn lease_disk(root: &Path) -> DiskClass {
    let store = FsStore::new(root).expect("store");
    let key = oss_format::lease_key("", "n1").expect("key");
    let mut buf = vec![0u8; oss_format::MAX_LEASE_BYTES];
    let read = store
        .read_register(&key, &mut buf)
        .expect("read")
        .expect("lease");
    oss_format::NodeLease::parse(&buf[..read.len])
        .expect("parses")
        .disk
}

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

#[test]
fn a_holder_says_its_disk_class_in_its_lease_and_follows_the_switch() {
    let dir = TempDir::new("ebs-disk-class-boot");
    let root = dir.path().join("store");
    std::fs::create_dir_all(&root).unwrap();
    seed(&root);
    let node = node(&root, &dir.path().join("copies"));
    // Measured before the node enrols, so its first lease says it.
    assert_eq!(lease_disk(&root), DiskClass::Flood, "the first lease");
    assert!(
        until(30, || lease_disk(&root) == DiskClass::Flood),
        "the lease says {:?}",
        lease_disk(&root)
    );
    let off = br#"{"persistent":{"cluster.routing.allocation.disk.threshold_enabled":false}}"#;
    let put = support::request(node.addr(), "PUT", "/_cluster/settings", Some(off));
    assert_eq!(put.status, 200, "{}", put.text());
    assert!(
        until(30, || lease_disk(&root) == DiskClass::Ok),
        "the lease says {:?}",
        lease_disk(&root)
    );
}
