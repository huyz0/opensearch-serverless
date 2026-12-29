//! docs/specs/search-shards: `_search_shards` lists the shards a search of
//! the indices visits, each a started primary on no node, narrowed by
//! `routing` and a `preference` of `_shards:`, from the descriptors alone.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::suite_rig;

use oss_blob::S3Op;
use serde_json::{Value, json};
use suite_rig::{Cluster, wait_for};

fn json_of(text: &str) -> Value {
    serde_json::from_str(text).expect("json")
}

fn cluster() -> Cluster {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    for (index, settings) in [
        ("three", r#""number_of_shards":3"#),
        ("one", r#""number_of_shards":1"#),
        ("two", r#""number_of_shards":2"#),
        ("part", r#""number_of_shards":4,"routing_partition_size":2"#),
        (
            "scaled",
            r#""number_of_shards":2,"number_of_routing_shards":8"#,
        ),
    ] {
        let made = cluster.call(
            0,
            "PUT",
            &format!("/{index}"),
            Some(&format!(r#"{{"settings":{{"index":{{{settings}}}}}}}"#)),
        );
        assert_eq!(made.status, 200, "{}", made.text());
    }
    cluster
}

/// The (index, shard) pairs an answer lists, in its order.
fn listed(v: &Value) -> Vec<(String, u64)> {
    v["shards"]
        .as_array()
        .expect("shards")
        .iter()
        .map(|group| {
            let copies = group.as_array().expect("copies");
            assert_eq!(copies.len(), 1, "{group}");
            let s = &copies[0];
            assert_eq!(
                (
                    &s["state"],
                    &s["primary"],
                    &s["node"],
                    &s["relocating_node"]
                ),
                (&json!("STARTED"), &json!(true), &Value::Null, &Value::Null),
                "{s}"
            );
            (
                s["index"].as_str().expect("index").to_owned(),
                s["shard"].as_u64().expect("shard"),
            )
        })
        .collect()
}

#[test]
fn every_shard_of_the_indices_is_a_started_primary_on_no_node() {
    let cluster = cluster();
    let call = |method: &str, target: &str| cluster.call(0, method, target, None);
    let got = call("GET", "/three,one,two/_search_shards");
    assert_eq!(got.status, 200, "{}", got.text());
    let v = json_of(&got.text());
    assert_eq!(v["nodes"], json!({}), "{v}");
    assert_eq!(
        v["indices"],
        json!({"one": {}, "three": {}, "two": {}}),
        "{v}"
    );
    // Sorted as stock's `ShardId.compareTo`: shard id, then index name.
    let pairs = listed(&v);
    let want: Vec<(String, u64)> = [
        ("one", 0),
        ("three", 0),
        ("two", 0),
        ("three", 1),
        ("two", 1),
        ("three", 2),
    ]
    .iter()
    .map(|(i, s)| ((*i).to_owned(), *s))
    .collect();
    assert_eq!(pairs, want, "{v}");
    // POST answers as GET; a pattern and no index at all name the same.
    let post = json_of(&cluster.call(0, "POST", "/t*/_search_shards", None).text());
    assert_eq!(listed(&post).len(), 5, "{post}");
    let all = json_of(&call("GET", "/_search_shards").text());
    assert_eq!(listed(&all).len(), 12, "{all}");
    // A preference of _shards: lists those it names; another lists all.
    let some = json_of(&call("GET", "/three/_search_shards?preference=_shards:2,0|_local").text());
    let ids: Vec<u64> = listed(&some).into_iter().map(|(_, s)| s).collect();
    assert_eq!(ids, [0, 2], "{some}");
    let local = json_of(&call("GET", "/three/_search_shards?preference=_local").text());
    assert_eq!(listed(&local).len(), 3, "{local}");
    // A routing value lists the one shard a search routed by it visits.
    let routed = json_of(&call("GET", "/three/_search_shards?routing=r").text());
    let shard = listed(&routed);
    assert_eq!(shard.len(), 1, "{routed}");
    let search = json_of(
        &cluster
            .call(
                0,
                "GET",
                &format!("/three/_search?routing=r&preference=_shards:{}", shard[0].1),
                None,
            )
            .text(),
    );
    assert_eq!(search["_shards"]["total"], 1, "{search}");
    // A routing partition lists every shard, as a search of it visits
    // every one; a scaled routing lists the one shard a search visits.
    for (index, want) in [("part", 4), ("scaled", 1)] {
        let listing = json_of(&call("GET", &format!("/{index}/_search_shards?routing=r")).text());
        let search = json_of(&call("GET", &format!("/{index}/_search?size=0&routing=r")).text());
        assert_eq!(listed(&listing).len(), want, "{index}: {listing}");
        assert_eq!(search["_shards"]["total"], want, "{index}: {search}");
    }
}

#[test]
fn a_missing_name_is_skipped_and_what_is_not_served_is_refused() {
    let cluster = cluster();
    let call = |target: &str| cluster.call(0, "GET", target, None);
    let lenient = json_of(&call("/three,nope/_search_shards").text());
    assert_eq!(listed(&lenient).len(), 3, "{lenient}");
    let strict = call("/nope/_search_shards?ignore_unavailable=false");
    assert_eq!(strict.status, 404, "{}", strict.text());
    for (target, words) in [
        (
            "/three/_search_shards?preference=_shards:x",
            "number_format_exception",
        ),
        ("/three/_search_shards?nope=1", "nope"),
    ] {
        let r = call(target);
        assert_eq!(r.status, 400, "{target}: {}", r.text());
        assert!(r.text().contains(words), "{target}: {}", r.text());
    }
}

#[test]
fn listing_reads_only_descriptors() {
    let cluster = cluster();
    let before = S3Op::ALL.map(|op| cluster.sent(op));
    let r = cluster.call(0, "GET", "/three,one/_search_shards", None);
    assert_eq!(r.status, 200, "{}", r.text());
    let sent: Vec<(S3Op, u64)> = S3Op::ALL
        .iter()
        .zip(before)
        .map(|(op, b)| (*op, cluster.sent(*op).saturating_sub(b)))
        .collect();
    // One descriptor GET a concrete name, no LIST; the node's own lease
    // traffic writes, never reads, in this window.
    let gets = sent
        .iter()
        .find(|(op, _)| *op == S3Op::Get)
        .map_or(0, |(_, n)| *n);
    let lists = sent
        .iter()
        .find(|(op, _)| *op == S3Op::List)
        .map_or(0, |(_, n)| *n);
    assert_eq!((gets, lists), (2, 0), "{sent:?}");
}
