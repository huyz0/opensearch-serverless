//! docs/specs/ebs-accept AC-1: a booted node creates an `ebs` index only
//! while `serverless.storage.ebs.enabled` is on and every live lease says
//! its build serves `ebs`; the descriptor carries the `ebs` format; turning
//! the switch off refuses new ones and keeps the existing one.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

#[path = "support/mod.rs"]
mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, FsStore};
use oss_node::boot::{Node, start};
use oss_testkit::TempDir;

const EBS: &str =
    r#"{"settings":{"index.serverless.storage.mode":"ebs","index.serverless.bucket":"off"}}"#;

fn node(store: &Arc<dyn BlobStore>, root: &Path) -> Node {
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    oss_meta::ClusterConfig::new(Arc::clone(store), "")
        .unwrap()
        .update(
            &[
                (
                    "cluster.routing.allocation.disk.threshold_enabled",
                    Some("false"),
                ),
                // An `ebs` index is written to the quorum log: a fleet
                // without it is refused before the switch is asked.
                ("serverless.wal.node_log.quorum.enabled", Some("true")),
                (
                    "serverless.wal.node_log.quorum.replica.enabled",
                    Some("true"),
                ),
            ],
            &mut buf,
        )
        .unwrap();
    let copies = root.join("copies").display().to_string();
    let root = root.display().to_string();
    let lookup = |key: &str| match key {
        "OSS_LOCAL_COPY_DIR" => Some(copies.clone()),
        "OSS_LOCAL_COPY_BYTES" => Some("16777216".to_owned()),
        "OSS_LOCAL_COPY_MAX_EXTENTS" => Some("1000".to_owned()),
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".to_owned()),
        // The members a create checks are set by the dead-log pass.
        "OSS_JANITOR_EVERY_MS" => Some("200".to_owned()),
        _ => None,
    };
    let (config, _) = oss_node::boot::persisted::node_config(lookup).expect("valid");
    start(&config).expect("starts")
}

/// The status of creating `name` with `body`, retried until `want` or 30 s.
fn create_until(node: &Node, name: &str, body: &str, want: u16) -> (u16, String) {
    let deadline = Instant::now()
        .checked_add(Duration::from_secs(30))
        .expect("a near instant");
    loop {
        let made = support::request(
            node.addr(),
            "PUT",
            &format!("/{name}"),
            Some(body.as_bytes()),
        );
        if made.status == want || Instant::now() > deadline {
            return (made.status, made.text());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn switch(node: &Node, on: bool) {
    let body = format!(r#"{{"persistent":{{"serverless.storage.ebs.enabled":{on}}}}}"#);
    let set = support::request(
        node.addr(),
        "PUT",
        "/_cluster/settings",
        Some(body.as_bytes()),
    );
    assert_eq!(set.status, 200, "{}", set.text());
}

#[test]
fn an_ebs_index_is_created_only_while_the_switch_is_on() {
    let dir = TempDir::new("ebs-accept-boot");
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(dir.path()).unwrap());
    let node = node(&store, dir.path());
    let off = support::request(node.addr(), "PUT", "/early", Some(EBS.as_bytes()));
    assert_eq!(off.status, 501, "{}", off.text());
    assert!(
        off.text().contains("serverless.storage.ebs.enabled"),
        "{}",
        off.text()
    );

    switch(&node, true);
    let (status, text) = create_until(&node, "logs", EBS, 200);
    assert_eq!(status, 200, "{text}");
    let descriptors =
        oss_meta::DescriptorStore::new(Arc::clone(&store), "", oss_meta::DeleteMode::Tombstone)
            .unwrap();
    let mut buf = vec![0u8; 1 << 20];
    let record = descriptors.get("logs", &mut buf).unwrap().expect("created");
    assert_eq!(record.format, oss_format::EBS_FORMAT);
    let plain = support::request(node.addr(), "PUT", "/plain", Some(b"{}"));
    assert_eq!(plain.status, 200, "{}", plain.text());
    let mut buf = vec![0u8; 1 << 20];
    let record = descriptors
        .get("plain", &mut buf)
        .unwrap()
        .expect("created");
    assert_eq!(record.format, oss_format::PLAIN_FORMAT);

    switch(&node, false);
    let (status, text) = create_until(&node, "later", EBS, 501);
    assert_eq!(status, 501, "{text}");
    let kept = support::request(node.addr(), "GET", "/logs/_settings", None);
    assert_eq!(kept.status, 200, "{}", kept.text());
    assert!(kept.text().contains(r#""ebs""#), "{}", kept.text());
}
