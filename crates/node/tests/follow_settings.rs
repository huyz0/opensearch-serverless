//! docs/specs/dynamic-commit-and-painless-limits AC-4 and AC-5: a booted node
//! follows the checkpoint age and the Painless limits in the cluster register
//! while it runs, from its first read at start, with the tail overlay on or
//! off. A process of its own, because the Painless limits are process-wide.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

#[path = "support/mod.rs"]
mod support;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, FsStore};
use oss_node::boot::{Node, NodeConfig, start};
use oss_reader::painless_switch::{self, Limits};
use oss_testkit::TempDir;

const AGE: &str = "serverless.wal.node_log.commits.checkpoint_millis";
const STATEMENTS: &str = "serverless.scripting.painless.max_statements";
const IR_NODES: &str = "serverless.scripting.painless.max_ir_nodes";

/// The two tests each boot a node, which puts the default limits in force.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// Held for a test: one at a time, and the default limits back after it,
/// whether it passed or not.
struct Turn(#[allow(dead_code)] MutexGuard<'static, ()>);

impl Turn {
    fn take() -> Self {
        Self(ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        painless_switch::set_limits(painless_switch::native_compile());
    }
}

fn config(root: &std::path::Path, overlay: &str) -> NodeConfig {
    let root = root.display().to_string();
    NodeConfig::from_lookup(|key: &str| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                "OSS_LEASE_TTL_MS" => "30000",
                "OSS_CLUSTER_SETTINGS_POLL_MS" => "50",
                "OSS_TAIL_OVERLAY" => overlay,
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid")
}

fn put(node: &Node, key: &str, value: &str) -> u16 {
    let body = format!(r#"{{"persistent":{{"{key}":{value}}}}}"#);
    support::request(
        node.addr(),
        "PUT",
        "/_cluster/settings",
        Some(body.as_bytes()),
    )
    .status
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(20), "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

// AC-4
#[test]
fn a_running_node_follows_the_checkpoint_age_and_the_painless_limits() {
    let _turn = Turn::take();
    let dir = TempDir::new("follow-settings");
    let node = start(&config(dir.path(), "true")).expect("starts");
    assert_eq!(node.checkpoint_age(), Some(Duration::from_secs(60)));
    assert_eq!(put(&node, AGE, r#""10000""#), 200);
    assert_eq!(put(&node, STATEMENTS, r#""5000""#), 200);
    wait_for("the cluster's age is in force", || {
        node.checkpoint_age() == Some(Duration::from_secs(10))
    });
    wait_for("the cluster's limit is in force", || {
        Limits::current().statements == 5_000
    });
    // Out of bounds: refused by the route, nothing stored.
    assert_eq!(put(&node, AGE, r#""999""#), 400);
    assert_eq!(put(&node, STATEMENTS, r#""10000001""#), 400);
    assert_eq!(put(&node, STATEMENTS, r#""0""#), 400);
    assert_eq!(put(&node, AGE, "null"), 200);
    assert_eq!(put(&node, STATEMENTS, "null"), 200);
    wait_for("removing the age returns to the default", || {
        node.checkpoint_age() == Some(Duration::from_secs(60))
    });
    wait_for("removing the limit returns to the default", || {
        Limits::current().statements == Limits::DEFAULT.statements
    });
}

// AC-5
#[test]
fn a_node_starts_with_what_the_register_names_and_follows_it_with_the_overlay_off() {
    let _turn = Turn::take();
    let dir = TempDir::new("settings-at-start");
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(dir.path()).expect("store"));
    let register = oss_meta::ClusterConfig::new(Arc::clone(&store), "").expect("register");
    let mut buf = vec![0u8; 6 * oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    register
        .update(&[(AGE, Some("20000")), (IR_NODES, Some("700"))], &mut buf)
        .expect("written");
    let node = start(&config(dir.path(), "false")).expect("starts");
    assert_eq!(node.refresh_visibility(), None);
    assert_eq!(node.checkpoint_age(), Some(Duration::from_secs(20)));
    assert_eq!(Limits::current().ir_nodes, 700);
    register
        .update(&[(AGE, Some("30000")), (IR_NODES, None)], &mut buf)
        .expect("written");
    wait_for("the next age is in force", || {
        node.checkpoint_age() == Some(Duration::from_secs(30))
    });
    wait_for("the removed limit is back at its default", || {
        Limits::current().ir_nodes == Limits::DEFAULT.ir_nodes
    });
}

// docs/specs/write-hold-during-takeover AC-16: a node on a cluster whose
// register was never written holds writes for the default window, not none,
// and follows the register once it is written.
#[test]
fn a_node_on_a_register_never_written_holds_writes_for_the_default_window() {
    let _turn = Turn::take();
    let dir = TempDir::new("follow-hold-default");
    let node = start(&config(dir.path(), "true")).expect("starts");
    assert_eq!(node.write_hold(), Some(Duration::from_secs(10)));
    assert_eq!(put(&node, "serverless.write.hold_millis", "2500"), 200);
    wait_for("the window follows the register", || {
        node.write_hold() == Some(Duration::from_millis(2500))
    });
}
