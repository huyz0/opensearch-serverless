//! docs/specs/serverless-clusters, slot moves: a source seals the shards of
//! an index in a frozen slot; the seal outlives the map and the process,
//! and lifting it lets writes in again.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use oss_testkit::TempDir;

use crate::serverless_clusters_forward::{boot, map, send};

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("{e}: {text}"))
}

/// The PUTs a node has made, from its metrics.
fn puts(node: &oss_node::boot::Node) -> f64 {
    let reply = crate::support::request(node.addr(), "GET", "/_prometheus/metrics", None);
    reply
        .text()
        .lines()
        .filter(|l| l.starts_with("oss_s3_requests_total{op=\"put\"}"))
        .filter_map(|l| l.rsplit(' ').next()?.trim().parse::<f64>().ok())
        .sum()
}

fn refused_sealed(node: &oss_node::boot::Node, id: u32) {
    let (status, text) = send(node, "PUT", &format!("/tenant-42_x/_doc/{id}"), Some("{}"));
    assert_eq!(status, 503, "{text}");
    assert_eq!(
        json(&text)["error"]["type"],
        "serverless_slot_sealed",
        "{text}"
    );
}

// AC-28
#[test]
fn a_sealed_shard_takes_no_write_until_lifted_even_after_a_restart() {
    let dir = TempDir::new("moves-seal");
    let a = boot(dir.path(), "na");
    let origins = format!("a=http://{},b=http://127.0.0.1:1", a.addr());
    map(&a, "a", &origins, "1;_;0-16383=a");
    let (status, text) = send(
        &a,
        "PUT",
        "/tenant-42_x",
        Some(r#"{"settings":{"number_of_shards":2}}"#),
    );
    assert_eq!(status, 200, "{text}");
    for id in 0..20 {
        let (status, text) = send(&a, "PUT", &format!("/tenant-42_x/_doc/{id}"), Some("{}"));
        assert_eq!(status, 201, "{text}");
    }
    let (status, text) = send(&a, "PUT", "/tenant-42_x/_alias/tenant-42_all", None);
    assert_eq!(status, 200, "{text}");
    let seal = "/_serverless/slot_moves/_seal?index=tenant-42_x";
    // Not frozen yet, no index, a bad flag, the cluster's own: refused.
    let (status, text) = send(&a, "POST", seal, None);
    assert_eq!(status, 409, "{text}");
    map(&a, "a", &origins, "2;_;0-5000=a>b;5001-16383=a");
    let (status, text) = send(&a, "POST", seal, None);
    assert_eq!(status, 409, "{text}");
    map(&a, "a", &origins, "3;_;0-5000=a>b!;5001-16383=a");
    let (status, text) = send(&a, "POST", "/_serverless/slot_moves/_seal", None);
    assert_eq!(status, 400, "{text}");
    let (status, text) = send(
        &a,
        "POST",
        "/_serverless/slot_moves/_seal?index=nope_x",
        None,
    );
    assert_eq!(status, 404, "{text}");
    let (status, text) = send(&a, "POST", &format!("{seal}&lift=maybe"), None);
    assert_eq!(status, 400, "{text}");
    let (status, text) = send(
        &a,
        "POST",
        "/_serverless/slot_moves/_seal?index=.plugins-ml-config",
        None,
    );
    assert_eq!(status, 409, "{text}");
    let (status, text) = send(
        &a,
        "POST",
        "/_serverless/slot_moves/_seal?index=tenant-42_all",
        None,
    );
    assert_eq!(status, 400, "{text}");
    // Sealed: both shards.
    let (status, text) = send(&a, "POST", seal, None);
    assert_eq!(status, 200, "{text}");
    let answer = json(&text);
    assert_eq!(answer["shards"], 2, "{text}");
    assert_eq!(answer["failed"], 0, "{text}");
    // Asked again, it writes nothing; a node's own writes elsewhere may
    // fall in a window, so the count is taken until one holds only it.
    let quiet = (0..20).any(|_| {
        let before = puts(&a);
        let (status, text) = send(&a, "POST", seal, None);
        assert_eq!(status, 200, "{text}");
        puts(&a) == before
    });
    assert!(quiet, "a second seal wrote to the store");
    // Thawed in the map, the seal still refuses writes.
    map(&a, "a", &origins, "4;_;0-5000=a>b;5001-16383=a");
    refused_sealed(&a, 100);
    // Every write acknowledged before the seal reads back after a restart,
    // and the process that takes the shards keeps the seal.
    drop(a);
    let a = boot(dir.path(), "na");
    for id in 101..111 {
        refused_sealed(&a, id);
    }
    // A reader may answer behind until the writer opened the shards again.
    let counted = (0..50).find_map(|_| {
        let (status, text) = send(&a, "GET", "/tenant-42_x/_count", None);
        if status == 200 && json(&text)["_shards"]["failed"] == 0 {
            return Some(json(&text)["count"].clone());
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        None
    });
    assert_eq!(counted, Some(serde_json::json!(20)));
    // Lifted while the move has not ended: writes go on.
    let (status, text) = send(&a, "POST", &format!("{seal}&lift=true"), None);
    assert_eq!(status, 200, "{text}");
    let (status, text) = send(&a, "PUT", "/tenant-42_x/_doc/102", Some("{}"));
    assert_eq!(status, 201, "{text}");
}
