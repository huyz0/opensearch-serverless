//! docs/specs/lease-heartbeat AC-3: a started node picks the heartbeat mode
//! up from the persisted cluster settings and says so on its lease.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::boot::{config_tail, wait_for};

use std::sync::Arc;

use oss_blob::{BlobStore, FsStore};
use oss_meta::ClusterConfig;
use oss_node::boot::start;
use oss_testkit::TempDir;

fn advertises(root: &std::path::Path, id: &str) -> bool {
    let store = FsStore::new(root).expect("store");
    let key = oss_format::lease_key("", id).expect("key");
    let mut buf = vec![0u8; 1 << 16];
    let Some(read) = store.read_register(&key, &mut buf).expect("reads") else {
        return false;
    };
    let lease = oss_format::NodeLease::parse(&buf[..read.len]).expect("parses");
    oss_cluster::lease::heartbeat::answers_heartbeats(&lease)
}

fn set_mode(root: &std::path::Path, mode: &str) {
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(root).expect("store"));
    ClusterConfig::new(store, "")
        .expect("config")
        .update(
            &[("serverless.lease.heartbeat", Some(mode))],
            &mut vec![0u8; 1 << 16],
        )
        .expect("writes");
}

#[test]
fn a_node_whose_cluster_settings_name_verdict_advertises_the_heartbeat_role() {
    let dir = TempDir::new("boot-heartbeat-on");
    set_mode(dir.path(), "verdict");
    let _node = start(&config_tail(dir.path(), "n1", "30000", None, None)).expect("starts");
    wait_for("the lease names the heartbeat role", || {
        advertises(dir.path(), "n1")
    });
}

#[test]
fn a_node_on_a_cluster_that_never_wrote_a_setting_advertises_it() {
    // No cluster settings register at all: the default, `verdict`, is in force.
    let dir = TempDir::new("boot-heartbeat-default");
    let _node = start(&config_tail(dir.path(), "n1", "30000", None, None)).expect("starts");
    wait_for("the lease names the heartbeat role", || {
        advertises(dir.path(), "n1")
    });
}

#[test]
fn a_node_whose_cluster_settings_name_off_never_advertises_it() {
    let dir = TempDir::new("boot-heartbeat-off");
    set_mode(dir.path(), "off");
    let _node = start(&config_tail(dir.path(), "n1", "30000", None, None)).expect("starts");
    // Past the first ping tick (5 s) and renewal ticks.
    std::thread::sleep(std::time::Duration::from_secs(7));
    assert!(!advertises(dir.path(), "n1"));
}
