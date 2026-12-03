//! docs/specs/live-plugin-switches AC-9: the heap an idle node holds with
//! every switchable plugin off, in the register at start or turned off live,
//! is no more than with every one on. Measured at about 23.7 MiB in each case
//! in a debug build, within 2 KiB of each other: an idle plugin holds nothing
//! of note on or off. Its own binary, because the counting allocator is
//! process-wide.

// ARITH: heap sizes in bytes, far below usize::MAX; an overflow panics the
// test, which fails it as it should.
#![allow(clippy::arithmetic_side_effects, clippy::disallowed_methods)]

#[path = "support/mod.rs"]
mod support;

use std::sync::Arc;
use std::time::Duration;

use oss_blob::{BlobStore, FsStore};
use oss_meta::ClusterConfig;
use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::{CountingAllocator, PeakWindow, TempDir, counting_allocator};

#[global_allocator]
static ALLOC: CountingAllocator = counting_allocator();

const SWITCHES: [&str; 12] = [
    "serverless.sql.enabled",
    "serverless.ppl.enabled",
    "serverless.ml.enabled",
    "serverless.async_search.enabled",
    "serverless.observability.enabled",
    "serverless.reports.enabled",
    "serverless.ism.enabled",
    "serverless.ad.enabled",
    "serverless.notifications.enabled",
    "serverless.ltr.enabled",
    "serverless.knn.enabled",
    "serverless.nested.enabled",
];

/// Allowance for heap that is not the plugins': the register's larger
/// record, and buffers sized by what a loop last read.
const SLACK: usize = 16 << 10;

/// Longer than one tick of the plugin loops, so each has run once.
const SETTLE: Duration = Duration::from_secs(7);

fn boot(root: &str) -> Node {
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root,
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

fn write_all(root: &TempDir, value: &str) {
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(root.path()).expect("store"));
    let pairs: Vec<_> = SWITCHES.iter().map(|k| (*k, Some(value))).collect();
    let mut buf = vec![0u8; 1 << 16];
    ClusterConfig::new(store, "")
        .expect("config")
        .update(&pairs, &mut buf)
        .expect("written");
}

/// Waits until the process's live heap has not fallen for a second: a node
/// dropped just before may still be freeing on its own threads, and a
/// baseline taken then would count that freeing against the next node.
fn quiesce() {
    let mut last = ALLOC.allocated();
    let mut steady = 0;
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(200));
        let now = ALLOC.allocated();
        steady = if now < last { 0 } else { steady + 1 };
        if steady == 5 {
            return;
        }
        last = now;
    }
}

/// Live heap a node holds once settled, above what was live before it booted.
fn held(root: &TempDir, then_off_live: bool) -> (usize, Option<usize>) {
    quiesce();
    let window = PeakWindow::start(&ALLOC);
    let node = boot(root.path().to_str().expect("utf-8"));
    std::thread::sleep(SETTLE);
    let first = window.live_bytes();
    let mut second = None;
    if then_off_live {
        let body = format!(
            "{{\"persistent\":{{{}}}}}",
            SWITCHES
                .iter()
                .map(|k| format!("\"{k}\":false"))
                .collect::<Vec<_>>()
                .join(",")
        );
        let reply = support::request(
            node.addr(),
            "PUT",
            "/_cluster/settings",
            Some(body.as_bytes()),
        );
        assert_eq!(reply.status, 200, "{}", reply.text());
        std::thread::sleep(SETTLE);
        second = Some(window.live_bytes());
    }
    drop(node);
    (first, second)
}

#[test]
fn plugins_switched_off_hold_no_more_heap_than_on() {
    // A first boot pays for the process's one-time state.
    let warm = TempDir::new("plugins-mem-warm");
    let _ = held(&warm, false);

    let off = TempDir::new("plugins-mem-off");
    write_all(&off, "false");
    let (off_start, _) = held(&off, false);
    let on = TempDir::new("plugins-mem-on");
    write_all(&on, "true");
    let (on_start, off_live) = held(&on, true);
    let off_live = off_live.expect("measured");
    eprintln!("live heap: on {on_start}, off at start {off_start}, turned off {off_live}");
    assert!(
        off_start <= on_start + SLACK,
        "off at start {off_start} > on {on_start}"
    );
    assert!(
        off_live <= on_start + SLACK,
        "turned off {off_live} > on {on_start}"
    );
}
