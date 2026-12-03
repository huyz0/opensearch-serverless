//! docs/specs/index-segments: `/{index}/_segments` draws each live shard's
//! segments from its commit manifest, a register GET a shard.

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

// docs/specs/index-segments AC-1
#[test]
fn each_live_commits_segments_at_a_get_a_shard() {
    let r = rig();
    index(&r, "logs", 2);
    publish(
        &r,
        "logs",
        0,
        &[
            ("segments_3", 100),
            ("_0.cfs", 1000),
            ("_0.si", 300),
            ("_1.si", 300),
            ("_1_Lucene912_0.doc", 400),
        ],
        Some(7),
    );
    let (reply, read) = sent(&r, || get(&r, "/logs/_segments"));
    assert_eq!(reply.status, 200, "{}", reply.text());
    let v: Value = serde_json::from_str(&reply.text()).expect("json");
    assert_eq!(
        v["_shards"],
        serde_json::json!({"total": 2, "successful": 2, "failed": 0}),
        "{v}"
    );
    let shards = &v["indices"]["logs"]["shards"];
    assert!(shards.get("1").is_none(), "nothing published: {v}");
    let copy = &shards["0"][0];
    assert_eq!(copy["routing"]["state"], "STARTED", "{v}");
    assert_eq!(copy["routing"]["primary"], true, "{v}");
    assert!(copy["routing"]["node"].is_null(), "{v}");
    assert_eq!(copy["num_committed_segments"], 2, "{v}");
    assert_eq!(copy["num_search_segments"], 2, "{v}");
    let s0 = &copy["segments"]["_0"];
    assert_eq!(s0["generation"], 0, "{v}");
    assert_eq!(s0["size_in_bytes"], 1300, "{v}");
    assert_eq!(s0["memory_in_bytes"], 0, "{v}");
    assert_eq!(s0["committed"], true, "{v}");
    assert_eq!(s0["search"], true, "{v}");
    assert_eq!(s0["compound"], true, "{v}");
    assert!(
        s0.get("attributes").is_none(),
        "stock draws none when empty: {v}"
    );
    let s1 = &copy["segments"]["_1"];
    assert_eq!(s1["generation"], 1, "{v}");
    assert_eq!(s1["size_in_bytes"], 700, "{v}");
    assert_eq!(s1["compound"], false, "{v}");
    assert!(s1.get("num_docs").is_none(), "a shard of two segments: {v}");
    assert_eq!(read, [(S3Op::Get, 3)], "a GET the index and a GET a shard");
    budget::check("index.segments.requests", 3, "one index of two shards");
}

// docs/specs/index-segments AC-2
#[test]
fn a_one_segment_shard_draws_its_live_count() {
    let r = rig();
    index(&r, "one", 1);
    publish(&r, "one", 0, &[("_a.si", 10), ("_a.cfs", 90)], Some(7));
    let v: Value = serde_json::from_str(&get(&r, "/one/_segments").text()).expect("json");
    let s = &v["indices"]["one"]["shards"]["0"][0]["segments"]["_a"];
    assert_eq!(s["num_docs"], 7, "{v}");
    assert_eq!(s["generation"], 10, "base 36: {v}");
    assert_eq!(s["size_in_bytes"], 100, "{v}");
    index(&r, "two", 1);
    publish(&r, "two", 0, &[("_0.si", 5)], Some(1));
    let both: Value =
        serde_json::from_str(&get(&r, "/one,two/_segments").text()).expect("two indices");
    assert!(both["indices"]["one"]["shards"]["0"].is_array(), "{both}");
    assert!(both["indices"]["two"]["shards"]["0"].is_array(), "{both}");
    assert_eq!(both["_shards"]["total"], 2, "{both}");
}

// docs/specs/index-segments AC-3
#[test]
fn a_failed_read_is_counted_and_the_bounds_hold() {
    let r = rig();
    index(&r, "bad", 2);
    publish(&r, "bad", 0, &[("_0.si", 10)], None);
    let at = ShardRef {
        index: "bad",
        uuid: "bad-uuid",
        shard: 1,
    };
    r.store
        .create_register(&at.manifest_key("").expect("key"), b"not a manifest")
        .expect("published");
    let v: Value = serde_json::from_str(&get(&r, "/bad/_segments").text()).expect("json");
    assert_eq!(
        v["_shards"],
        serde_json::json!({"total": 2, "successful": 1, "failed": 1}),
        "{v}"
    );
    assert!(v["indices"]["bad"]["shards"].get("1").is_none(), "{v}");
    assert!(v["indices"]["bad"]["shards"]["0"].is_array(), "{v}");
    index(&r, "empty", 1);
    index(&r, "last", 1);
    publish(&r, "last", 0, &[("_0.si", 5)], Some(1));
    let mid: Value = serde_json::from_str(&get(&r, "/bad,empty,last/_segments").text())
        .expect("an index with no segments in the middle");
    assert!(mid["indices"].get("empty").is_none(), "{mid}");
    assert!(mid["indices"]["last"]["shards"]["0"].is_array(), "{mid}");
    assert_eq!(
        get(&r, "/missing/_segments?ignore_unavailable=true").status,
        200
    );
    index(&r, "hundred", 100);
    let (at, read) = sent(&r, || get(&r, "/hundred/_segments"));
    assert_eq!(at.status, 200, "{}", at.text());
    assert_eq!(
        read,
        [(S3Op::Get, 101)],
        "at the bound, every shard is read"
    );
    index(&r, "big", 101);
    let (reply, read) = sent(&r, || get(&r, "/big/_segments"));
    assert_eq!(reply.status, 400, "{}", reply.text());
    assert!(reply.text().contains("too_many_shards"), "{}", reply.text());
    assert_eq!(read, [(S3Op::Get, 1)], "the descriptor alone");
    assert_eq!(get(&r, "/missing/_segments").status, 404);
}

// docs/specs/index-segments AC-4
#[test]
fn past_the_segment_bound_the_answer_is_refused() {
    let r = rig();
    index(&r, "many", 1);
    // ALLOC: a test manifest of single-file segments.
    let names: Vec<String> = (0..5_001).map(|g| format!("_{g}.si")).collect();
    let files: Vec<(&str, u64)> = names.iter().map(|n| (n.as_str(), 1)).collect();
    publish(&r, "many", 0, &files, None);
    let refused = get(&r, "/many/_segments");
    assert_eq!(refused.status, 400, "{}", refused.text());
    assert!(
        refused.text().contains("too_many_segments"),
        "{}",
        refused.text()
    );
    index(&r, "most", 1);
    let names: Vec<String> = (0..5_000).map(|g| format!("_{g}.si")).collect();
    let files: Vec<(&str, u64)> = names.iter().map(|n| (n.as_str(), 1)).collect();
    publish(&r, "most", 0, &files, None);
    let at = get(&r, "/most/_segments");
    assert_eq!(at.status, 200);
    let v: Value = serde_json::from_str(&at.text()).expect("json");
    assert_eq!(
        v["indices"]["most"]["shards"]["0"][0]["num_committed_segments"],
        5_000
    );
}
