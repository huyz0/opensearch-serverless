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
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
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
    // A node of another cluster started last holds the process's change
    // hook, as one in another test may: the writer must not need it.
    let other = TempDir::new("plugin-switches-other");
    let _stranger = start(&config(other.path(), "n9", "60000")).expect("starts");
    assert!(reports_served(&peer));
    put(&writer, "serverless.reports.enabled", "false");
    wait_for("the writer applies its own update at once", || {
        !reports_served(&writer)
    });
    wait_for("the peer follows at its poll", || !reports_served(&peer));
}

fn served(node: &Node, method: &str, path: &str) -> bool {
    // Absent, a path is no handler (400), or 405 where another route takes
    // its shape with other methods.
    let r = call(node, method, path, None);
    !(r.status == 405 || r.status == 400 && r.text().contains("no handler found"))
}

fn creates(node: &Node, index: &str, mapping: &str) -> u16 {
    let body = format!(r#"{{"mappings":{{"properties":{mapping}}}}}"#);
    call(node, "PUT", &format!("/{index}"), Some(&body)).status
}

const PLUGINS: [(&str, &str, &str); 4] = [
    (
        "serverless.ism.enabled",
        "GET",
        "/_plugins/_ism/policies/p1",
    ),
    (
        "serverless.ad.enabled",
        "GET",
        "/_plugins/_anomaly_detection/detectors/d1",
    ),
    // `/_ltr/_model`, not `/_ltr`, which `GET /{index}` answers once LTR is off.
    ("serverless.ltr.enabled", "GET", "/_ltr/_model"),
    ("serverless.knn.enabled", "GET", "/_plugins/_knn/models/m1"),
];

// AC-5, AC-6
#[test]
fn ism_ad_ltr_knn_and_nested_turn_off_and_on_while_the_node_runs() {
    let dir = TempDir::new("plugin-switches-more");
    let node = start(&config(dir.path(), "n1", "50")).expect("starts");
    for (_, method, path) in PLUGINS {
        assert!(served(&node, method, path), "{path} on by default");
    }
    let vector = r#"{"v":{"type":"knn_vector","dimension":2,"method":{"name":"hnsw","engine":"lucene","space_type":"l2"}}}"#;
    let nested = r#"{"n":{"type":"nested"}}"#;
    for (key, _, _) in PLUGINS {
        put(&node, key, "false");
    }
    put(&node, "serverless.nested.enabled", "false");
    for (_, method, path) in PLUGINS {
        wait_for(path, || !served(&node, method, path));
    }
    wait_for("nested refused", || creates(&node, "n-off", nested) == 400);
    assert_eq!(creates(&node, "v-off", vector), 400, "knn_vector refused");
    for (key, _, _) in PLUGINS {
        put(&node, key, "null");
    }
    put(&node, "serverless.nested.enabled", "true");
    for (_, method, path) in PLUGINS {
        wait_for(path, || served(&node, method, path));
    }
    wait_for("nested accepted", || creates(&node, "n-on", nested) == 200);
    assert_eq!(creates(&node, "v-on", vector), 200, "knn_vector accepted");
}

// docs/specs/sql-query-settings AC-2
#[test]
fn the_query_settings_write_turns_sql_off_and_on_and_refuses_the_rest() {
    let dir = TempDir::new("query-settings");
    let node = start(&config(dir.path(), "n1", "50")).expect("starts");
    let put = |body: &str| call(&node, "PUT", "/_plugins/_query/settings", Some(body));
    let enabled = || {
        let r = call(&node, "GET", "/_plugins/_query/settings", None);
        let v: serde_json::Value = serde_json::from_str(&r.text()).expect("json");
        v["persistent"]["plugins"]["sql"]["enabled"].clone()
    };
    assert!(sql_served(&node));
    let r = put(r#"{"persistent":{"plugins.sql.enabled":false}}"#);
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(!sql_served(&node));
    assert_eq!(enabled(), serde_json::json!(false));
    let r = put(r#"{"transient":{"plugins":{"sql":{"enabled":true}}}}"#);
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(sql_served(&node));
    let r = put(r#"{"persistent":{"plugins.query.size_limit":10}}"#);
    assert_eq!(r.status, 501, "{}", r.text());
    assert_eq!(put("[]").status, 400);
}
