//! docs/specs/shard-modes: a node creates an index with a shard mode and
//! routes its documents by the unit layout (AC-2, AC-3, AC-5), through REST
//! on one real node over the emulator.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

mod suite_rig;

use oss_cluster::routing::{DocumentRouting, ShardMode, UnitLayout};
use suite_rig::{Cluster, wait_for};

fn one() -> Cluster {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    cluster
}

fn create(cluster: &Cluster, index: &str, settings: &str) -> suite_rig::Reply {
    cluster.call(
        0,
        "PUT",
        &format!("/{index}"),
        Some(&format!("{{\"settings\":{settings}}}")),
    )
}

#[test]
fn a_create_takes_the_javas_modes_and_refuses_anything_else() {
    let cluster = one();
    let made = create(
        &cluster,
        "ad",
        r#"{"index.serverless.shard_mode":"adaptive","number_of_shards":5}"#,
    );
    assert_eq!(made.status, 200, "{}", made.text());
    let made = create(
        &cluster,
        "fx",
        r#"{"index":{"serverless.shard_mode":" Fixed ","number_of_shards":3}}"#,
    );
    assert_eq!(made.status, 200, "{}", made.text());
    for (index, mode, shards) in [("ad", "adaptive", 5), ("fx", "fixed", 3)] {
        let got = cluster.call(0, "GET", &format!("/{index}/_settings"), None);
        let text = got.text();
        assert_eq!(got.status, 200, "{text}");
        assert!(
            text.contains(&format!("\"shard_mode\":\"{mode}\"")),
            "{text}"
        );
        assert!(
            text.contains(&format!("\"number_of_shards\":\"{shards}\"")),
            "{text}"
        );
    }

    let bad = create(
        &cluster,
        "bad",
        r#"{"index.serverless.shard_mode":"bogus"}"#,
    );
    assert_eq!(bad.status, 400, "{}", bad.text());
    assert!(
        bad.text()
            .contains("[index.serverless.shard_mode] must be [fixed] or [adaptive], got [bogus]"),
        "{}",
        bad.text()
    );
    let partitioned = create(
        &cluster,
        "part",
        r#"{"index.serverless.shard_mode":"fixed","number_of_shards":3,"index.routing_partition_size":2}"#,
    );
    assert_eq!(partitioned.status, 400, "{}", partitioned.text());
    assert_eq!(cluster.call(0, "HEAD", "/bad", None).status, 404);
    assert_eq!(cluster.call(0, "HEAD", "/part", None).status, 404);
}

/// Bulk-indexes `ids` with `refresh=true`, the odd ones under a routing value.
fn bulk(cluster: &Cluster, index: &str, ids: std::ops::Range<u32>) {
    let mut body = String::new();
    for id in ids {
        let routing = if id % 2 == 1 {
            format!(",\"routing\":\"r{id}\"")
        } else {
            String::new()
        };
        body.push_str(&format!(
            "{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"d{id}\"{routing}}}}}\n{{\"n\":{id}}}\n"
        ));
    }
    let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&body));
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
}

/// The unit each hit of a search of `index` came from, by id.
fn hit_shards(cluster: &Cluster, index: &str) -> Vec<(String, u32)> {
    let r = cluster.call(
        0,
        "POST",
        &format!("/{index}/_search"),
        Some(r#"{"size":1000,"explain":true,"query":{"match_all":{}}}"#),
    );
    let text = r.text();
    assert_eq!(r.status, 200, "{text}");
    let mut out = Vec::new();
    for part in text.split(r#""_shard":"["#).skip(1) {
        let shard: u32 = part
            .split('[')
            .nth(1)
            .and_then(|s| s.split(']').next())
            .and_then(|s| s.parse().ok())
            .expect("a shard number");
        let id = part
            .split(r#""_id":""#)
            .nth(1)
            .and_then(|s| s.split('"').next())
            .expect("an id")
            .to_owned();
        out.push((id, shard));
    }
    out
}

#[test]
fn a_fixed_index_puts_and_finds_every_document_in_the_unit_its_layout_names() {
    let cluster = one();
    let made = create(
        &cluster,
        "fx",
        r#"{"index.serverless.shard_mode":"fixed","number_of_shards":3}"#,
    );
    assert_eq!(made.status, 200, "{}", made.text());
    bulk(&cluster, "fx", 0..200);
    for id in 200..230u32 {
        let put = cluster.call(
            0,
            "PUT",
            &format!("/fx/_doc/d{id}?refresh=true"),
            Some(&format!("{{\"n\":{id}}}")),
        );
        assert!(put.status == 200 || put.status == 201, "{}", put.text());
    }
    let layout = UnitLayout::initial(ShardMode::Fixed, 3).expect("layout");
    let legacy = DocumentRouting::legacy(3, 1).expect("legacy");
    let units = DocumentRouting::Units(&layout);
    let routing_of = |n: u32| (n < 200 && n % 2 == 1).then(|| format!("r{n}"));
    let mut differs = 0;
    let hits = hit_shards(&cluster, "fx");
    assert_eq!(hits.len(), 230);
    for (id, shard) in hits {
        let n: u32 = id[1..].parse().expect("a number");
        let routing = routing_of(n);
        let want = units.shard_for(&id, routing.as_deref()).expect("routes");
        assert_eq!(shard, want, "{id}");
        differs += usize::from(legacy.shard_for(&id, routing.as_deref()).expect("legacy") != want);
        let path = match &routing {
            Some(r) => format!("/fx/_doc/{id}?routing={r}"),
            None => format!("/fx/_doc/{id}"),
        };
        let got = cluster.call(0, "GET", &path, None);
        assert!(
            got.text().contains("\"found\":true"),
            "{path}: {}",
            got.text()
        );
    }
    // Core's function would have put some of them elsewhere.
    assert!(differs > 10, "{differs}");
}

#[test]
fn an_adaptive_index_is_one_unit_whatever_it_declares() {
    let cluster = one();
    let made = create(
        &cluster,
        "ad",
        r#"{"index.serverless.shard_mode":"adaptive","number_of_shards":4}"#,
    );
    assert_eq!(made.status, 200, "{}", made.text());
    bulk(&cluster, "ad", 0..50);
    let hits = hit_shards(&cluster, "ad");
    assert_eq!(hits.len(), 50);
    assert!(hits.iter().all(|(_, shard)| *shard == 0));
    let refresh = cluster.call(0, "POST", "/ad/_refresh", None);
    assert!(refresh.text().contains("\"total\":1"), "{}", refresh.text());
    let count = cluster.call(0, "GET", "/ad/_count", None);
    assert!(count.text().contains("\"count\":50"), "{}", count.text());
    // Only unit 0 has a head: the declared shards 1 to 3 are no units.
    assert!(cluster.owner_slot("ad", 0).is_some());
    assert!((1..4).all(|s| cluster.owner_slot("ad", s).is_none()));
}
