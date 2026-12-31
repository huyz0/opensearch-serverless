//! docs/specs/serverless-clusters, slot moves: the source pages through the
//! names it holds in slots its map moves to another cluster.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use oss_testkit::TempDir;

use crate::serverless_clusters_forward::{boot, map, send};
use crate::support;

/// The LISTs a node has made, from its metrics.
fn lists(node: &oss_node::boot::Node) -> f64 {
    let reply = support::request(node.addr(), "GET", "/_prometheus/metrics", None);
    assert_eq!(reply.status, 200, "{}", reply.text());
    reply
        .text()
        .lines()
        .filter(|l| l.starts_with("oss_s3_requests_total{op=\"list\"}"))
        .filter_map(|l| l.rsplit(' ').next()?.trim().parse::<f64>().ok())
        .sum()
}

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("{e}: {text}"))
}

// AC-26
#[test]
fn a_source_lists_the_names_its_moving_slots_hold() {
    let dir = TempDir::new("moves-a");
    let a = boot(dir.path(), "na");
    let origins = format!("a=http://{},b=http://127.0.0.1:1", a.addr());
    // tenant-42 -> 3554, initech -> 11329: both a's before the move.
    map(&a, "a", &origins, "1;_;0-16383=a");
    for name in ["tenant-42_x", "tenant-42_y", "tenant-42_z", "initech_x"] {
        let (status, text) = send(&a, "PUT", &format!("/{name}"), Some("{}"));
        assert_eq!(status, 200, "{text}");
    }
    // An alias in the slot is a catalog name too, and a deleted index stays
    // a raw name until its entry is swept: the caller reads each name.
    let (status, text) = send(&a, "PUT", "/tenant-42_x/_alias/tenant-42_all", None);
    assert_eq!(status, 200, "{text}");
    let (status, text) = send(&a, "DELETE", "/tenant-42_z", None);
    assert_eq!(status, 200, "{text}");
    let path = "/_serverless/slot_moves/_names?target=b";
    // No move yet: nothing to list.
    let (status, text) = send(&a, "GET", path, None);
    assert_eq!(status, 409, "{text}");
    // tenant-42's slot moves to b.
    map(&a, "a", &origins, "2;_;0-5000=a>b;5001-16383=a");
    let (status, text) = send(&a, "GET", "/_serverless/slot_moves/_names", None);
    assert_eq!(status, 400, "{text}");
    let (status, text) = send(&a, "GET", "/_serverless/slot_moves/_names?target=c", None);
    assert_eq!(status, 409, "{text}");
    let (status, text) = send(&a, "GET", "/_serverless/slot_moves/_names?target=B", None);
    assert_eq!(status, 400, "{text}");
    let long = "x".repeat(300);
    let (status, text) = send(&a, "GET", &format!("{path}&after={long}"), None);
    assert_eq!(status, 400, "{text}");
    // One page, one LIST; a node's own LISTs elsewhere may fall in the
    // same window, so the count is taken until a window holds only it.
    let mut page = serde_json::Value::Null;
    let one = (0..20).any(|_| {
        let before = lists(&a);
        let (status, text) = send(&a, "GET", path, None);
        assert_eq!(status, 200, "{text}");
        page = json(&text);
        let made = lists(&a) - before;
        assert!(made >= 1.0, "a page made no LIST");
        made == 1.0
    });
    assert!(one, "a page made more than one LIST");
    assert_eq!(page["epoch"], 2);
    assert_eq!(
        page["names"],
        serde_json::json!(["tenant-42_all", "tenant-42_x", "tenant-42_y", "tenant-42_z"])
    );
    assert_eq!(page["next"], serde_json::Value::Null);
    // Frozen, the list is the same; a page resumes after a name, also one
    // the catalog does not hold.
    map(&a, "a", &origins, "3;_;0-5000=a>b!;5001-16383=a");
    let (status, text) = send(&a, "GET", &format!("{path}&after=tenant-42_x"), None);
    assert_eq!(status, 200, "{text}");
    assert_eq!(
        json(&text)["names"],
        serde_json::json!(["tenant-42_y", "tenant-42_z"])
    );
    let (status, text) = send(&a, "GET", &format!("{path}&after=tenant-42_x0"), None);
    assert_eq!(status, 200, "{text}");
    assert_eq!(
        json(&text)["names"],
        serde_json::json!(["tenant-42_y", "tenant-42_z"])
    );
}
