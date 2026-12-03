//! docs/specs/cat-segments: `_cat/segments` draws each live shard's
//! segments from its commit manifest, a register GET a shard.

#[path = "cluster_support/mod.rs"]
mod cluster_support;

use cluster_support::{get, index, rig, sent};
use oss_blob::S3Op;
use oss_format::{FileLocation, ManifestEntry, ShardRef, encode_manifest_with_docs};
use oss_testkit::budget;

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

// docs/specs/cat-segments AC-1, AC-2
#[test]
fn a_row_is_a_segment_of_each_live_commit_at_a_get_a_shard() {
    let r = rig();
    index(&r, "logs", 2);
    publish(
        &r,
        "logs",
        0,
        &[
            ("segments_3", 100),
            ("_0.cfs", 1000),
            ("_0.cfe", 20),
            ("_0.si", 300),
            ("_1.si", 300),
            ("_1_Lucene912_0.doc", 400),
            ("_1_1.liv", 8),
        ],
        Some(7),
    );
    let (reply, read) = sent(&r, || get(&r, "/_cat/segments/logs?v&bytes=b"));
    assert_eq!(reply.status, 200, "{}", reply.text());
    let text = reply.text();
    let mut lines = text.lines();
    let header: Vec<&str> = lines.next().expect("header").split_whitespace().collect();
    assert_eq!(
        header,
        [
            "index",
            "shard",
            "prirep",
            "segment",
            "generation",
            "size",
            "size.memory",
            "committed",
            "searchable",
            "compound"
        ]
    );
    let rows: Vec<Vec<&str>> = lines.map(|l| l.split_whitespace().collect()).collect();
    assert_eq!(
        rows,
        [
            [
                "logs", "0", "p", "_0", "0", "1320", "0", "true", "true", "true"
            ],
            [
                "logs", "0", "p", "_1", "1", "708", "0", "true", "true", "false"
            ],
        ],
        "{text}"
    );
    assert_eq!(read, [(S3Op::Get, 3)], "a GET the index and a GET a shard");
    budget::check("cat.segments.requests", 3, "one index of two shards");
}

// docs/specs/cat-segments AC-3
#[test]
fn the_columns_answer_by_alias_and_docs_only_when_named() {
    let r = rig();
    index(&r, "one", 2);
    publish(&r, "one", 0, &[("_a.si", 10), ("_a.cfs", 90)], Some(5));
    publish(&r, "one", 1, &[("_0.si", 10), ("_1.si", 10)], Some(9));
    let got = get(
        &r,
        "/_cat/segments/one?h=i,s,seg,g,si,dc&bytes=b&format=json",
    );
    assert_eq!(got.status, 200, "{}", got.text());
    let v: serde_json::Value = serde_json::from_str(&got.text()).expect("json");
    assert_eq!(v[0]["seg"], "_a", "{v}");
    assert_eq!(v[0]["g"], "10", "base 36: {v}");
    assert_eq!(v[0]["si"], "100", "{v}");
    assert_eq!(v[0]["dc"], "5", "a one-segment shard's docs: {v}");
    assert_eq!(v[1]["s"], "1", "{v}");
    assert!(v[1]["dc"].is_null() || v[1]["dc"] == "null", "{v}");
    assert_eq!(v.as_array().map(Vec::len), Some(3), "{v}");
    let sorted = get(&r, "/_cat/segments/one?h=seg,size&s=size:desc");
    assert_eq!(sorted.text(), "_a 100b\n_0 10b\n_1 10b\n", "by bytes");
    // A unit is read only when the size is drawn.
    assert_eq!(get(&r, "/_cat/segments/one?h=seg&bytes=bogus").status, 200);
    assert_eq!(get(&r, "/_cat/segments/one?bytes=bogus").status, 400);
    let plain = get(&r, "/_cat/segments/one?v");
    assert!(!plain.text().contains("docs.count"), "{}", plain.text());
}

// docs/specs/cat-segments AC-4
#[test]
fn past_the_shard_bound_nothing_is_read() {
    let r = rig();
    index(&r, "hundred", 100);
    let (at, read) = sent(&r, || get(&r, "/_cat/segments/hundred"));
    assert_eq!(at.status, 200, "{}", at.text());
    assert_eq!(
        read,
        [(S3Op::Get, 101)],
        "at the bound, every shard is read"
    );
    index(&r, "big", 101);
    let (reply, read) = sent(&r, || get(&r, "/_cat/segments/big"));
    assert_eq!(reply.status, 400, "{}", reply.text());
    assert!(reply.text().contains("too_many_shards"), "{}", reply.text());
    assert_eq!(read, [(S3Op::Get, 1)], "the descriptor alone");
}

// docs/specs/cat-segments AC-5
#[test]
fn past_the_row_bound_the_table_is_refused() {
    let r = rig();
    index(&r, "many", 1);
    // ALLOC: a test manifest of single-file segments.
    let names: Vec<String> = (0..5_001).map(|g| format!("_{g}.si")).collect();
    let files: Vec<(&str, u64)> = names.iter().map(|n| (n.as_str(), 1)).collect();
    publish(&r, "many", 0, &files, None);
    let refused = get(&r, "/_cat/segments/many");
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
    let at = get(&r, "/_cat/segments/most?h=seg");
    assert_eq!(at.status, 200);
    assert_eq!(at.text().lines().count(), 5_000);
}
