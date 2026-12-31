//! docs/specs/meta-hint-repair: a node whose hint was lost, and whose own poll
//! is an hour away, still learns of a cluster settings change from a peer.

use crate::support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_node::boot::{Node, NodeConfig, start};
use oss_node::writer::RefreshVisibility::{Everywhere, Owner};
use oss_testkit::TempDir;

fn config(root: &std::path::Path, id: &str, poll_ms: &str) -> NodeConfig {
    let root = root.display().to_string();
    NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => id,
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" => crate::spare_addr(),
                "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                "OSS_LEASE_TTL_MS" => "30000",
                "OSS_CLUSTER_SETTINGS_POLL_MS" => poll_ms,
                "OSS_META_PROBE_MS" => "50",
                "OSS_LEASE_REFRESH_MS" => "50",
                "OSS_TAIL_OVERLAY" => "true",
                "OSS_REFRESH_VISIBILITY" => "owner",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid")
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(30), "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn nodes_seen(node: &Node) -> u64 {
    let health = support::request(node.addr(), "GET", "/_cluster/health", None);
    let text = health.text();
    text.split_once("\"number_of_nodes\":")
        .and_then(|(_, rest)| {
            rest.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
                .parse()
                .ok()
        })
        .unwrap_or(0)
}

#[test]
fn a_node_that_missed_the_hint_reads_a_change_a_peer_has_applied() {
    let dir = TempDir::new("meta-repair");
    // The first node polls fast; the second would not poll for an hour.
    let fast = start(&config(dir.path(), "n1", "50")).expect("starts");
    let slow = start(&config(dir.path(), "n2", "3600000")).expect("starts");
    wait_for("each sees both", || {
        nodes_seen(&fast) == 2 && nodes_seen(&slow) == 2
    });
    assert_eq!(slow.refresh_visibility(), Some(Owner));
    // No hint goes out for the write below: whichever node hears it, only the
    // digest can carry it to the slow one.
    oss_meta::set_change_hook(Arc::new(|_| {}));
    let body = r#"{"persistent":{"serverless.search.refresh_visibility":"everywhere"}}"#;
    let put = support::request(
        fast.addr(),
        "PUT",
        "/_cluster/settings",
        Some(body.as_bytes()),
    );
    assert_eq!(put.status, 200, "{}", put.text());
    wait_for("the fast node polls it in", || {
        fast.refresh_visibility() == Some(Everywhere)
    });
    wait_for("the slow node learns it from a probe", || {
        slow.refresh_visibility() == Some(Everywhere)
    });
}
