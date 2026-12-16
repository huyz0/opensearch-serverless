//! docs/specs/cat-docs-count: `_cat/indices` draws `docs.count` and its kin
//! from each live shard's commit manifest only when asked.

#[path = "cluster_support/mod.rs"]
mod cluster_support;

use cluster_support::{get, index, rig, sent};
use oss_blob::S3Op;
use oss_format::{FileLocation, ManifestEntry, ShardRef, encode_manifest_with_docs};
use oss_testkit::budget;

fn put_register(r: &cluster_support::Rig, name: &str, shard: u32, value: &[u8]) {
    let uuid = format!("{name}-uuid");
    let at = ShardRef {
        index: name,
        uuid: &uuid,
        shard,
    };
    r.store
        .create_register(&at.manifest_key("").expect("key"), value)
        .expect("published");
}

/// Publishes a commit of one file of 9 bytes with no document count.
fn publish(r: &cluster_support::Rig, name: &str, shard: u32, lengths: &[u64]) {
    let entries = [ManifestEntry {
        name: "_0.si",
        location: FileLocation::Whole { term_dir: "t=1" }.encode(),
        length: lengths[0],
    }];
    let value =
        encode_manifest_with_docs(3, Some("n1"), &entries, -1, -1, None, None).expect("manifest");
    put_register(r, name, shard, &value);
}

/// Publishes shard `shard` of `name`'s commit with `docs` live documents.
fn publish_docs(r: &cluster_support::Rig, name: &str, shard: u32, docs: Option<u64>) {
    let entries = [ManifestEntry {
        name: "_0.si",
        location: FileLocation::Whole { term_dir: "t=1" }.encode(),
        length: 10,
    }];
    let value =
        encode_manifest_with_docs(3, Some("n1"), &entries, -1, -1, None, docs).expect("manifest");
    put_register(r, name, shard, &value);
}

#[test]
fn the_doc_columns_sum_each_live_commit_when_asked_and_cost_a_get_a_shard() {
    let r = rig();
    index(&r, "logs", 2);
    publish_docs(&r, "logs", 0, Some(7));
    publish_docs(&r, "logs", 1, Some(5));
    // Nothing published: no documents.
    index(&r, "empty", 1);
    // A manifest that records no count: unknown, never a short sum.
    index(&r, "old", 1);
    publish(&r, "old", 0, &[9]);
    // One shard counted and one not: still unknown, not the known one's.
    index(&r, "half", 2);
    publish_docs(&r, "half", 0, Some(3));
    publish(&r, "half", 1, &[9]);
    // A shard whose commit does not read.
    index(&r, "torn", 1);
    put_register(&r, "torn", 0, b"not a manifest");
    let (reply, read) = sent(&r, || {
        get(
            &r,
            "/_cat/indices/logs,empty,old,half,torn?h=index,docs.count,docs.deleted,pri.docs.count,pri.docs.deleted,dc,dd&format=json",
        )
    });
    assert_eq!(reply.status, 200, "{}", reply.text());
    // An unknown count is a JSON null, not the string.
    let row = |i: &str, v: &str| {
        let (count, deleted) = if v == "null" {
            ("null".to_owned(), "null".to_owned())
        } else {
            (format!("\"{v}\""), "\"0\"".to_owned())
        };
        format!(
            r#"{{"index":"{i}","docs.count":{count},"docs.deleted":{deleted},"pri.docs.count":{count},"pri.docs.deleted":{deleted},"dc":{count},"dd":{deleted}}}"#
        )
    };
    let want = format!(
        "[{}]",
        [
            row("logs", "12"),
            row("empty", "0"),
            row("old", "null"),
            row("half", "null"),
            row("torn", "null"),
        ]
        .join(",")
    );
    assert_eq!(reply.text(), want);
    assert_eq!(
        read,
        [(S3Op::Get, 5 + 7)],
        "a GET an index and a GET a shard"
    );
    let (_, three) = sent(&r, || get(&r, "/_cat/indices/logs,empty,old?h=dc"));
    budget::check(
        "cat.docs_count.requests",
        three.iter().map(|(_, n)| n).sum(),
        "three indices of four shards",
    );
    // Sorted by count, the order is the counts', not the names' or the request's.
    index(&r, "big", 1);
    publish_docs(&r, "big", 0, Some(100));
    let desc = get(&r, "/_cat/indices/empty,logs,big?h=index&s=docs.count:desc");
    assert_eq!(desc.text(), "big\nlogs\nempty\n");
    let asc = get(&r, "/_cat/indices/big,logs,empty?h=index&s=dc");
    assert_eq!(asc.text(), "empty\nlogs\nbig\n");
    let (plain, read) = sent(&r, || get(&r, "/_cat/indices/logs,empty"));
    assert!(!plain.text().contains("docs"), "{}", plain.text());
    assert_eq!(
        read,
        [(S3Op::Get, 2)],
        "no shard read unless docs are drawn"
    );
}

/// `_cat/shards` draws `docs` from the read `store` makes (docs/specs/cat-shards AC-4).
#[test]
fn docs_draws_each_shard_count_from_the_same_read_as_store() {
    let r = rig();
    index(&r, "logs", 3);
    publish_docs(&r, "logs", 0, Some(7));
    publish_docs(&r, "logs", 1, Some(25));
    // A manifest that records no count is unknown, never 0.
    publish_docs(&r, "logs", 2, None);
    let (reply, asked) = sent(&r, || {
        get(&r, "/_cat/shards/logs?h=shard,docs,store&bytes=b")
    });
    assert_eq!(reply.text(), "0 7  10\n1 25 10\n2    10\n");
    assert!(asked.iter().all(|(op, _)| *op == S3Op::Get), "{asked:?}");
    // One read a shard serves both columns: the count of GETs is the same as
    // for `store` alone.
    let (_, store_only) = sent(&r, || get(&r, "/_cat/shards/logs?h=store"));
    assert_eq!(asked, store_only, "docs rides on the store read");
    // The aliases, and a sort by the count reading it though undrawn.
    assert_eq!(get(&r, "/_cat/shards/logs?h=d").text(), "7\n25\n\n");
    assert_eq!(get(&r, "/_cat/shards/logs?h=dc").text(), "7\n25\n\n");
    assert_eq!(
        get(&r, "/_cat/shards/logs?h=shard&s=docs:desc").text(),
        "1\n0\n2\n"
    );
    // The default columns read no shard.
    let (plain, asked) = sent(&r, || get(&r, "/_cat/shards/logs"));
    assert_eq!(
        plain.text(),
        "logs 0 p STARTED\nlogs 1 p STARTED\nlogs 2 p STARTED\n"
    );
    assert_eq!(asked, [(S3Op::Get, 1)], "{asked:?}");
}
