//! docs/specs/index-stats: `/_stats` and `/{index}/_stats` draw `docs` and
//! `store` from each live shard's commit manifest only when named, and every
//! other metric as stock-typed zeros.

#[path = "cluster_support/mod.rs"]
mod cluster_support;

use cluster_support::{get, index, rig, sent};
use oss_blob::S3Op;
use oss_format::{FileLocation, ManifestEntry, ShardRef, encode_manifest_with_docs};
use oss_testkit::budget;
use serde_json::Value;

/// Publishes shard `shard` of `name`'s commit as `files` of their lengths,
/// with `docs` live documents when given.
fn publish(
    r: &cluster_support::Rig,
    name: &str,
    shard: u32,
    files: &[(&str, u64)],
    docs: Option<u64>,
) {
    let entries: Vec<ManifestEntry<'_>> = files
        .iter()
        .map(|(file, length)| ManifestEntry {
            name: file,
            location: FileLocation::Whole { term_dir: "t=1" }.encode(),
            length: *length,
        })
        .collect();
    let value =
        encode_manifest_with_docs(3, Some("n1"), &entries, -1, -1, None, docs).expect("manifest");
    let uuid = format!("{name}-uuid");
    let at = ShardRef {
        index: name,
        uuid: &uuid,
        shard,
    };
    r.store
        .create_register(&at.manifest_key("").expect("key"), &value)
        .expect("published");
}

fn json(r: &cluster_support::Rig, path: &str) -> (u16, Value) {
    let reply = get(r, path);
    let v = serde_json::from_str(&reply.text()).unwrap_or(Value::Null);
    (reply.status, v)
}

/// The metrics a stats section draws, by name.
fn keys(section: &Value) -> Vec<String> {
    let mut k: Vec<String> = section
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    k.sort();
    k
}

// docs/specs/index-stats AC-1, AC-2
#[test]
fn docs_and_store_named_read_each_live_commit_at_a_get_a_shard() {
    let r = rig();
    index(&r, "logs", 2);
    publish(
        &r,
        "logs",
        0,
        &[("segments_3", 100), ("_0.cfs", 1000), ("_0.si", 220)],
        Some(7),
    );
    let (reply, read) = sent(&r, || get(&r, "/logs/_stats/docs,store"));
    assert_eq!(reply.status, 200, "{}", reply.text());
    let v: Value = serde_json::from_str(&reply.text()).expect("json");
    for section in [
        &v["indices"]["logs"]["primaries"],
        &v["indices"]["logs"]["total"],
        &v["_all"]["primaries"],
        &v["_all"]["total"],
    ] {
        assert_eq!(section["docs"]["count"], 7, "{v}");
        assert_eq!(section["docs"]["deleted"], 0, "{v}");
        assert_eq!(section["store"]["size_in_bytes"], 1320, "{v}");
        assert_eq!(section["store"]["reserved_in_bytes"], 0, "{v}");
        assert_eq!(keys(section), ["docs", "store"], "{v}");
    }
    assert_eq!(v["indices"]["logs"]["uuid"], "logs-uuid", "{v}");
    assert_eq!(
        v["_shards"],
        serde_json::json!({"total": 2, "successful": 2, "failed": 0}),
        "{v}"
    );
    assert_eq!(read, [(S3Op::Get, 3)], "a GET the index and a GET a shard");
    budget::check("index.stats.requests", 3, "one index of two shards");
}

// docs/specs/index-stats AC-3
#[test]
fn the_plain_call_draws_every_metric_but_docs_and_store_and_reads_no_shard() {
    let r = rig();
    index(&r, "logs", 2);
    publish(&r, "logs", 0, &[("_0.si", 10)], Some(3));
    let (reply, read) = sent(&r, || get(&r, "/logs/_stats"));
    assert_eq!(reply.status, 200, "{}", reply.text());
    let v: Value = serde_json::from_str(&reply.text()).expect("json");
    let total = &v["indices"]["logs"]["total"];
    assert_eq!(
        keys(total),
        [
            "completion",
            "fielddata",
            "flush",
            "get",
            "indexing",
            "merges",
            "query_cache",
            "recovery",
            "refresh",
            "request_cache",
            "search",
            "segments",
            "translog",
            "warmer"
        ],
        "{v}"
    );
    assert_eq!(total["indexing"]["index_total"], 0, "{v}");
    assert_eq!(total["search"]["query_failed"], 0, "stock's 3.x keys: {v}");
    assert_eq!(
        total["merges"]["unreferenced_file_cleanups_performed"], 0,
        "{v}"
    );
    assert_eq!(total["translog"]["earliest_last_modified_age"], 0, "{v}");
    assert_eq!(v["_all"]["primaries"]["search"]["query_total"], 0, "{v}");
    assert_eq!(read, [(S3Op::Get, 1)], "the descriptor alone");
    assert_eq!(
        json(&r, "/logs/_stats/_all").1["_all"]["total"],
        v["_all"]["total"]
    );
    let (status, merges) = json(&r, "/logs/_stats/merge");
    assert_eq!(status, 200);
    assert_eq!(keys(&merges["_all"]["total"]), ["merges"], "{merges}");
    for bad in [
        "/_stats/bogus",
        "/_stats/_all,docs",
        "/logs/_stats?level=bogus",
    ] {
        let (status, body) = json(&r, bad);
        assert_eq!(status, 400, "{bad}: {body}");
    }
    let (status, body) = json(&r, "/_stats/bogus,nope");
    assert_eq!(status, 400, "{body}");
    assert!(
        body.to_string()
            .contains("contains unrecognized metrics: [bogus, nope]"),
        "{body}"
    );
    let (status, shards) = json(&r, "/logs/_stats?level=shards");
    assert_eq!(status, 200, "{shards}");
    assert!(
        shards["indices"]["logs"].is_object(),
        "answered as indices: {shards}"
    );
    let (_, cluster) = json(&r, "/logs/_stats?level=cluster");
    assert!(cluster.get("indices").is_none(), "{cluster}");
    assert!(cluster.get("_all").is_some(), "{cluster}");
}

// docs/specs/index-stats AC-4
#[test]
fn a_commit_without_a_live_count_leaves_docs_out_never_a_short_sum() {
    let r = rig();
    index(&r, "old", 2);
    publish(&r, "old", 0, &[("_0.si", 10)], Some(4));
    publish(&r, "old", 1, &[("_1.si", 30)], None);
    let (status, v) = json(&r, "/old/_stats/docs,store");
    assert_eq!(status, 200, "{v}");
    for section in [&v["indices"]["old"]["total"], &v["_all"]["total"]] {
        assert!(section.get("docs").is_none(), "{v}");
        assert_eq!(section["store"]["size_in_bytes"], 40, "{v}");
    }
}

// docs/specs/index-stats AC-5
#[test]
fn past_the_shard_bound_no_commit_is_read() {
    let r = rig();
    index(&r, "hundred", 100);
    let (at, read) = sent(&r, || get(&r, "/hundred/_stats/store"));
    assert_eq!(at.status, 200, "{}", at.text());
    assert_eq!(
        read,
        [(S3Op::Get, 101)],
        "at the bound, every shard is read"
    );
    index(&r, "big", 101);
    let (reply, read) = sent(&r, || get(&r, "/big/_stats/store"));
    assert_eq!(reply.status, 400, "{}", reply.text());
    assert!(reply.text().contains("too_many_shards"), "{}", reply.text());
    assert_eq!(read, [(S3Op::Get, 1)], "the descriptor alone");
    let (status, plain) = json(&r, "/big/_stats");
    assert_eq!(status, 200, "{plain}");
    assert_eq!(plain["_shards"]["total"], 101, "{plain}");
}

// docs/specs/index-stats AC-6
#[test]
fn every_index_named_is_counted_and_a_missing_one_is_not_found() {
    let r = rig();
    index(&r, "a", 1);
    index(&r, "b", 1);
    publish(&r, "a", 0, &[("_0.si", 10)], Some(2));
    publish(&r, "b", 0, &[("_0.si", 5)], Some(3));
    let (plain, read) = sent(&r, || get(&r, "/_stats"));
    assert_eq!(plain.status, 200, "{}", plain.text());
    assert_eq!(
        read,
        [(S3Op::Get, 2), (S3Op::List, 1)],
        "a LIST page and a GET an index descriptor, no shard"
    );
    budget::check("index.stats.all.requests", 3, "two indices, no metric");
    let (status, v) = json(&r, "/_stats/docs");
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["_all"]["total"]["docs"]["count"], 5, "{v}");
    assert_eq!(v["indices"]["a"]["total"]["docs"]["count"], 2, "{v}");
    assert_eq!(v["indices"]["b"]["total"]["docs"]["count"], 3, "{v}");
    assert_eq!(json(&r, "/a,b/_stats/docs").1["_all"], v["_all"]);
    assert_eq!(json(&r, "/_all/_stats/docs").1["_all"], v["_all"]);
    let (status, missing) = json(&r, "/missing/_stats");
    assert_eq!(status, 404, "{missing}");
}

// docs/specs/index-stats AC-7
#[test]
fn a_shard_that_does_not_read_is_failed_and_its_index_sums_left_out() {
    let r = rig();
    index(&r, "bad", 2);
    index(&r, "good", 1);
    publish(&r, "bad", 0, &[("_0.si", 10)], Some(4));
    publish(&r, "good", 0, &[("_0.si", 5)], Some(3));
    let at = ShardRef {
        index: "bad",
        uuid: "bad-uuid",
        shard: 1,
    };
    r.store
        .create_register(&at.manifest_key("").expect("key"), b"not a manifest")
        .expect("published");
    let (status, v) = json(&r, "/bad,good/_stats/docs,store");
    assert_eq!(status, 200, "{v}");
    assert_eq!(
        v["_shards"],
        serde_json::json!({"total": 3, "successful": 2, "failed": 1}),
        "{v}"
    );
    for section in [&v["indices"]["bad"]["total"], &v["_all"]["total"]] {
        assert!(section.get("docs").is_none(), "never a short sum: {v}");
        assert!(section.get("store").is_none(), "never a short sum: {v}");
    }
    assert_eq!(v["indices"]["good"]["total"]["docs"]["count"], 3, "{v}");
}
