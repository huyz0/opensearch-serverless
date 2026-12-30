//! docs/specs/ebs-repair AC-7: a booted holder's process lost, its holdings
//! record is cleared by another holder after the grace; a holder restarted
//! within the grace keeps its record, and the pending entry ends.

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

/// The process owning node `id`'s holdings record.
fn owner(root: &Path, id: &str) -> Option<String> {
    Holdings::owner(&state(root), "", id).unwrap()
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

/// The node's `repair` stats, as JSON text.
fn repair_stats(addr: std::net::SocketAddr) -> String {
    let stats = support::request(addr, "GET", "/_nodes/_local/stats/serverless_copies", None);
    let text = stats.text();
    text.find(r#""repair":{"#)
        .map_or_else(|| text.to_string(), |at| text[at..].to_string())
}

fn grace(addr: std::net::SocketAddr, value: &str) {
    let body = format!(
        r#"{{"persistent":{{"cluster.routing.allocation.unassigned.node_left.delayed_timeout":"{value}"}}}}"#
    );
    let put = support::request(addr, "PUT", "/_cluster/settings", Some(body.as_bytes()));
    assert_eq!(put.status, 200, "{}", put.text());
}

// docs/specs/ebs-repair AC-7, AC-6
#[test]
fn a_lost_holders_record_is_cleared_after_the_grace_and_a_restarted_one_keeps_its_own() {
    let dir = TempDir::new("ebs-repair-boot");
    let root = dir.path().join("store");
    std::fs::create_dir_all(&root).unwrap();
    seed(&root);
    let copies = |n: &str| dir.path().join(format!("copies-{n}"));
    let first = node("n1", &root, &copies("1"));
    let lost = node("n2", &root, &copies("2"));
    let addr = first.addr();
    assert!(
        until(20, || owner(&root, "n2").is_some()),
        "n2 claims its record"
    );
    lost.crash();
    assert!(
        until(60, || owner(&root, "n2").is_none()
            && pending(&root).is_empty()),
        "cleared after the grace: owner {:?}, pending {:?}, stats {}",
        owner(&root, "n2"),
        pending(&root),
        support::request(addr, "GET", "/_nodes/_local/stats/serverless_copies", None).text()
    );
    // The register changes inside a repair round; its stats are published
    // when the round ends.
    assert!(
        until(10, || repair_stats(addr).contains(r#""cleared":1"#)),
        "{}",
        repair_stats(addr)
    );

    // A long grace: the restart below comes within it.
    grace(addr, "10m");
    let third = node("n3", &root, &copies("3"));
    assert!(until(20, || owner(&root, "n3").is_some()));
    let before = owner(&root, "n3");
    third.crash();
    assert!(
        until(60, || pending(&root) == ["n3"]),
        "the loss is pending: {:?}",
        pending(&root)
    );
    // Within the grace the record is kept.
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(owner(&root, "n3"), before, "kept within the grace");
    let restarted = node("n3", &root, &copies("3"));
    assert!(until(20, || owner(&root, "n3")
        .is_some_and(|o| Some(&o) != before.as_ref())));
    let after = owner(&root, "n3");
    grace(addr, "0");
    assert!(
        until(30, || pending(&root).is_empty()),
        "a revival ends the entry: {:?}",
        pending(&root)
    );
    assert_eq!(
        owner(&root, "n3"),
        after,
        "the restarted process keeps its record"
    );
    assert!(
        until(10, || repair_stats(addr)
            .contains(r#""cleared":1,"revived":1"#)),
        "ended as a revival, not a clear: {}",
        repair_stats(addr)
    );
    drop((first, restarted));
}
