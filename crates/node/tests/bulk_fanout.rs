//! A bulk that names many shards waits for one write-log window, not one a
//! shard: its groups are applied together. A write is acknowledged when its
//! window lands, so the time of a bulk is the number of windows it waits for.
#![cfg(feature = "writer")]
// ARITH: milliseconds from a measurement; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects, clippy::disallowed_methods)]

#[path = "support/mod.rs"]
mod support;

use std::time::Instant;

use oss_node::boot::{NodeConfig, start};
use oss_testkit::TempDir;

/// Milliseconds one bulk of `docs` documents takes against an index of
/// `shards` shards, the best of three.
fn bulk_millis(addr: std::net::SocketAddr, index: &str, shards: usize, docs: usize) -> u128 {
    let r = support::request(
        addr,
        "PUT",
        &format!("/{index}"),
        Some(format!(r#"{{"settings":{{"number_of_shards":{shards}}}}}"#).as_bytes()),
    );
    assert!((200..300).contains(&r.status), "{} {}", r.status, r.text());
    let mut best = u128::MAX;
    for round in 0..3 {
        let body: String = (0..docs)
            .map(|d| format!("{{\"index\":{{\"_id\":\"r{round}d{d}\"}}}}\n{{\"n\":{d}}}\n"))
            .collect();
        let at = Instant::now();
        let r = support::request(
            addr,
            "POST",
            &format!("/{index}/_bulk"),
            Some(body.as_bytes()),
        );
        assert!((200..300).contains(&r.status), "{} {}", r.status, r.text());
        assert!(r.text().contains("\"errors\":false"), "{}", r.text());
        best = best.min(at.elapsed().as_millis());
    }
    best
}

#[test]
fn a_bulk_over_many_shards_waits_for_one_window_not_one_a_shard() {
    let dir = TempDir::new("bulk-fanout");
    let root = dir.path().display().to_string();
    let lookup = |key: &str| match key {
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".to_owned()),
        _ => None,
    };
    let node = start(&NodeConfig::from_lookup(lookup).expect("valid")).expect("starts");
    let addr = node.addr();
    let one = bulk_millis(addr, "one", 1, 64);
    let many = bulk_millis(addr, "many", 8, 64);
    // Serial groups would take about eight windows; together, about one.
    assert!(
        many < one * 3,
        "a bulk over 8 shards took {many} ms against {one} ms over 1"
    );
}

#[test]
fn a_bulk_over_many_shards_answers_its_items_in_request_order() {
    let dir = TempDir::new("bulk-fanout-order");
    let root = dir.path().display().to_string();
    let lookup = |key: &str| match key {
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".to_owned()),
        _ => None,
    };
    let node = start(&NodeConfig::from_lookup(lookup).expect("valid")).expect("starts");
    let addr = node.addr();
    let r = support::request(
        addr,
        "PUT",
        "/ordered",
        Some(br#"{"settings":{"number_of_shards":8}}"#),
    );
    assert!((200..300).contains(&r.status), "{} {}", r.status, r.text());
    let body: String = (0..64)
        .map(|d| format!("{{\"index\":{{\"_id\":\"k{d:02}\"}}}}\n{{\"n\":{d}}}\n"))
        .collect();
    let r = support::request(addr, "POST", "/ordered/_bulk", Some(body.as_bytes()));
    assert!((200..300).contains(&r.status), "{} {}", r.status, r.text());
    let text = r.text();
    let mut at = 0;
    for d in 0..64 {
        let id = format!("\"_id\":\"k{d:02}\"");
        let found = text[at..]
            .find(&id)
            .unwrap_or_else(|| panic!("{id} missing or out of order in {text}"));
        at += found + id.len();
    }
}
