//! docs/specs/date-range-math AC-4: a `date_range` with date math bounds,
//! over three shards through REST, counts each document once against the
//! one instant the request was stamped with.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: test arithmetic is on small numbers; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use crate::suite_rig;

use suite_rig::{Cluster, wait_for};

const MAPPING: &str = r#"{"settings":{"index":{"number_of_shards":3}},"mappings":{"properties":{"at":{"type":"date"}}}}"#;

#[test]
fn a_date_range_of_now_math_counts_each_document_against_the_requests_instant() {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    let made = cluster.call(0, "PUT", "/events", Some(MAPPING));
    assert_eq!(made.status, 200, "{}", made.text());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after the epoch")
        .as_millis() as i64;
    let hour = 3_600_000;
    let mut body = String::new();
    for (i, at) in [
        now - 50 * hour,
        now - 30 * hour,
        now - hour,
        946_684_800_000,
    ]
    .iter()
    .enumerate()
    {
        body.push_str(&format!(
            "{{\"index\":{{\"_index\":\"events\",\"_id\":\"{i}\"}}}}\n{{\"at\":{at}}}\n"
        ));
    }
    let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&body));
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    let query = r#"{"size":0,"aggs":{"d":{"date_range":{"field":"at","ranges":[
        {"key":"old","to":"now-1d/d"},{"key":"recent","from":"now-1d/d","to":"now"}]}}}}"#;
    let mut counts = Vec::new();
    wait_for("the aggregation answers", 40, || {
        let r = cluster.call(0, "POST", "/events/_search", Some(query));
        assert_eq!(r.status, 200, "{}", r.text());
        let v: serde_json::Value = serde_json::from_str(&r.text()).expect("json");
        counts = v["aggregations"]["d"]["buckets"]
            .as_array()
            .expect("buckets")
            .iter()
            .map(|b| {
                (
                    b["key"].as_str().unwrap_or_default().to_owned(),
                    b["doc_count"].as_u64().unwrap_or(0),
                )
            })
            .collect();
        counts.iter().map(|c| c.1).sum::<u64>() == 4
    });
    // `now-1d/d` is the start of yesterday (UTC): the document 30 hours old
    // falls either side of it with the time of day, the 50-hour and 2000 ones
    // before it, the one an hour old after it.
    let yesterday = (now - 24 * hour) / (24 * hour) * (24 * hour);
    let old = 2 + u64::from(now - 30 * hour < yesterday);
    assert_eq!(
        counts,
        [("old".to_owned(), old), ("recent".to_owned(), 4 - old)]
    );
}
