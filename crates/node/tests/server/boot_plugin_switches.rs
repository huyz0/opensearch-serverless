//! docs/specs/live-plugin-switches: a running node turns a plugin off and on
//! as the cluster register says, with no restart.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use std::time::{Duration, Instant};

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;

use crate::support;

fn config(root: &std::path::Path, id: &str, poll: &str) -> NodeConfig {
    let root = root.display().to_string();
    let lookup = |key: &str| {
        Some(
            match key {
                "OSS_NODE_ID" => id,
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                "OSS_CLUSTER_SETTINGS_POLL_MS" => poll,
                "OSS_REPORTS" | "OSS_SQL" => "true",
                _ => return None,
            }
            .to_owned(),
        )
    };
    NodeConfig::from_lookup(lookup).expect("valid")
}

fn call(node: &Node, method: &str, target: &str, body: Option<&str>) -> support::Reply {
    support::request(node.addr(), method, target, body.map(str::as_bytes))
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(20), "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn put(node: &Node, key: &str, value: &str) {
    let body = format!(r#"{{"persistent":{{"{key}":{value}}}}}"#);
    let r = call(node, "PUT", "/_cluster/settings", Some(&body));
    assert_eq!(r.status, 200, "{}", r.text());
}

fn reports_served(node: &Node) -> bool {
    let r = call(node, "GET", "/_plugins/_reports/definitions", None);
    if r.status == 400 {
        assert!(r.text().contains("no handler found"), "{}", r.text());
        return false;
    }
    assert_eq!(r.status, 200, "{}", r.text());
    true
}

fn sql_served(node: &Node) -> bool {
    let r = call(
        node,
        "POST",
        "/_plugins/_sql",
        Some(r#"{"query":"SELECT 1"}"#),
    );
    !r.text().contains("plugins.sql.enabled setting is false")
}

// AC-1, AC-2
#[test]
fn a_plugin_turned_off_in_the_register_stops_answering_and_comes_back_on() {
    let dir = TempDir::new("plugin-switches");
    let node = start(&config(dir.path(), "n1", "50")).expect("starts");
    assert!(reports_served(&node));
    assert!(sql_served(&node));
    put(&node, "serverless.reports.enabled", "false");
    put(&node, "serverless.sql.enabled", "false");
    wait_for("reports off", || !reports_served(&node));
    wait_for("sql off", || !sql_served(&node));
    put(&node, "serverless.reports.enabled", "null");
    put(&node, "serverless.sql.enabled", "true");
    wait_for("reports back on its default", || reports_served(&node));
    wait_for("sql back on", || sql_served(&node));
}

// AC-3: a peer that did not take the update follows it at its poll.
#[test]
fn a_peer_follows_the_switch_at_its_next_read() {
    let dir = TempDir::new("plugin-switches-peer");
    let writer = start(&config(dir.path(), "n1", "60000")).expect("starts");
    let peer = start(&config(dir.path(), "n2", "50")).expect("starts");
    assert!(reports_served(&peer));
    put(&writer, "serverless.reports.enabled", "false");
    wait_for("the writer applies its own update at once", || {
        !reports_served(&writer)
    });
    wait_for("the peer follows at its poll", || !reports_served(&peer));
}
