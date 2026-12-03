//! docs/specs/cat-nodeattrs-pending: `_cat/nodeattrs` from the live leases,
//! and the pending tasks routes with no queue, none making a store request.

#[path = "cluster_support/mod.rs"]
mod cluster_support;

use cluster_support::{Rig, get, rig, sent};
use oss_format::NodeLease;

fn lease(id: &str, address: &str, zone: Option<&str>) -> NodeLease {
    let mut lease = NodeLease::new(id, &format!("{id}-e"), address, i64::MAX);
    lease.set_zone(zone.map(str::to_owned));
    lease
}

fn two_nodes() -> Rig {
    let r = rig();
    *r.fake.members.lock().expect("lock") = vec![
        lease("n1", "10.0.0.1:9300", Some("az1")),
        lease("n2", "10.0.0.2:9300", None),
    ];
    r
}

fn text(r: &Rig, target: &str) -> String {
    let (reply, requests) = sent(r, || get(r, target));
    assert_eq!(reply.status, 200, "{target}: {}", reply.text());
    assert!(requests.is_empty(), "{target}: {requests:?}");
    reply.text()
}

// docs/specs/cat-nodeattrs-pending AC-1
#[test]
fn nodeattrs_draws_each_live_nodes_zone_with_no_store_request() {
    let r = two_nodes();
    let plain = text(&r, "/_cat/nodeattrs?v");
    let rows: Vec<Vec<&str>> = plain
        .lines()
        .map(|l| l.split_whitespace().collect())
        .collect();
    assert_eq!(
        rows,
        [
            vec!["node", "host", "ip", "attr", "value"],
            vec!["n1", "10.0.0.1", "10.0.0.1", "zone", "az1"],
        ],
        "{plain}"
    );
}

// docs/specs/cat-nodeattrs-pending AC-2
#[test]
fn nodeattrs_answers_by_alias() {
    let r = rig();
    *r.fake.members.lock().expect("lock") = vec![
        lease("n1", "10.0.0.1:9300", Some("az1")),
        lease("node-with-a-long-id", "10.0.0.2:9300", Some("az2")),
    ];
    let got = text(
        &r,
        "/_cat/nodeattrs?h=name,nodeId,pid,po,attr.name,attr.value&format=json",
    );
    let v: serde_json::Value = serde_json::from_str(&got).expect("json");
    assert_eq!(v[0]["name"], "n1", "{got}");
    assert_eq!(v[0]["nodeId"], "n1", "{got}");
    assert_eq!(v[0]["pid"], std::process::id().to_string(), "{got}");
    assert_eq!(v[0]["po"], "9300", "{got}");
    assert_eq!(v[0]["attr.name"], "zone", "{got}");
    assert_eq!(v[0]["attr.value"], "az1", "{got}");
    assert_eq!(v[1]["nodeId"], "node-with-a-long-id", "the full id: {got}");
    assert!(
        v[1]["pid"].is_null() || v[1]["pid"] == "null",
        "another node's pid is not known: {got}"
    );
    assert_eq!(v[1]["attr.value"], "az2", "{got}");
    assert_eq!(v.as_array().map(Vec::len), Some(2), "{got}");
}

// docs/specs/cat-nodeattrs-pending AC-3
#[test]
fn pending_tasks_answer_an_empty_queue() {
    let r = two_nodes();
    let plain = text(&r, "/_cat/pending_tasks?v");
    assert_eq!(
        plain.split_whitespace().collect::<Vec<_>>(),
        ["insertOrder", "timeInQueue", "priority", "source"],
        "{plain}"
    );
    let aliased = text(&r, "/_cat/pending_tasks?v&h=o,s");
    assert_eq!(aliased.split_whitespace().collect::<Vec<_>>(), ["o", "s"]);
    let cluster = text(&r, "/_cluster/pending_tasks");
    let v: serde_json::Value = serde_json::from_str(&cluster).expect("json");
    assert_eq!(v, serde_json::json!({"tasks": []}));
}
