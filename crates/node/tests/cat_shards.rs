//! docs/specs/cat-shards: `_cat/shards` draws a started primary a live
//! shard from the index records alone, reads a shard's live commit only when
//! `store` is drawn, and refuses past its bounds before any read.

#[path = "cluster_support/mod.rs"]
mod cluster_support;

use cluster_support::{get, index, rig, sent};
use oss_blob::S3Op;
use oss_format::{FileLocation, ManifestEntry, ShardRef, encode_manifest};
use oss_testkit::budget;

fn publish(r: &cluster_support::Rig, name: &str, shard: u32, lengths: &[u64]) {
    let names: Vec<String> = (0..lengths.len()).map(|i| format!("_{i}.si")).collect();
    let entries: Vec<ManifestEntry<'_>> = names
        .iter()
        .zip(lengths)
        .map(|(file, length)| ManifestEntry {
            name: file,
            location: FileLocation::Whole { term_dir: "t=1" }.encode(),
            length: *length,
        })
        .collect();
    let value = encode_manifest(3, Some("n1"), &entries, -1, -1).expect("manifest");
    put_register(r, name, shard, &value);
}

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

#[test]
fn the_default_columns_draw_a_started_primary_a_shard_from_the_records_alone() {
    let r = rig();
    index(&r, "logs-a", 2);
    index(&r, "logs-b", 1);
    index(&r, "docs", 1);
    let (reply, asked) = sent(&r, || get(&r, "/_cat/shards/logs*?v"));
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(
        reply.text(),
        "index  shard prirep state\n\
         logs-a 0     p      STARTED\n\
         logs-a 1     p      STARTED\n\
         logs-b 0     p      STARTED\n"
    );
    // The pattern's LIST and a descriptor GET a match; no shard read.
    assert_eq!(asked, [(S3Op::Get, 2), (S3Op::List, 1)], "{asked:?}");
    let all = get(&r, "/_cat/shards?h=i,sh&s=i:desc");
    assert_eq!(all.text(), "logs-b 0\nlogs-a 0\nlogs-a 1\ndocs   0\n");
    let json = get(&r, "/_cat/shards/docs?format=json");
    assert_eq!(
        json.text(),
        r#"[{"index":"docs","shard":"0","prirep":"p","state":"STARTED"}]"#
    );
    assert_eq!(get(&r, "/_cat/shards/nope").status, 404);
    // No document count is held, so `docs` draws nothing, as an unknown
    // column does.
    assert_eq!(get(&r, "/_cat/shards/docs?h=index,docs").text(), "docs\n");
    assert_eq!(get(&r, "/_cat/shards/docs?pri=true").status, 400);
}

#[test]
fn store_reads_each_shard_commit_only_when_drawn() {
    let r = rig();
    index(&r, "logs", 2);
    publish(&r, "logs", 0, &[1000]);
    publish(&r, "logs", 1, &[2000, 48]);
    index(&r, "torn", 1);
    put_register(&r, "torn", 0, b"not a manifest");
    // Nothing published: an empty shard.
    index(&r, "empty", 1);
    assert_eq!(get(&r, "/_cat/shards/empty?h=store&bytes=b").text(), "0\n");
    let (reply, asked) = sent(&r, || {
        get(&r, "/_cat/shards/logs,torn?h=index,shard,store&bytes=b")
    });
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(reply.text(), "logs 0 1000\nlogs 1 2048\ntorn 0 null\n");
    assert!(asked.iter().all(|(op, _)| *op == S3Op::Get), "{asked:?}");
    budget::check(
        "cat.shards_store.requests",
        asked.iter().map(|(_, n)| n).sum(),
        "two indices of three shards drawing store",
    );
    assert_eq!(get(&r, "/_cat/shards/logs?h=sto").text(), "1000b\n2kb\n");
    // A sort by size reads the sizes it orders by, drawn or not.
    assert_eq!(
        get(&r, "/_cat/shards/logs?h=shard&s=store:desc").text(),
        "1\n0\n"
    );
    assert_eq!(get(&r, "/_cat/shards/logs?h=sto&bytes=zz").status, 400);
    // A sort key that cannot sort is refused before any commit is read.
    let (bad, asked) = sent(&r, || get(&r, "/_cat/shards/logs?h=store&s=bogus"));
    assert_eq!(bad.status, 400, "{}", bad.text());
    assert_eq!(asked, [(S3Op::Get, 1)], "{asked:?}");
}

#[test]
fn past_its_bounds_a_request_is_refused_before_any_shard_read() {
    let r = rig();
    for n in 0..3 {
        index(&r, &format!("wide-{n}"), 40);
    }
    // 120 shards: drawn without store, refused with it.
    assert_eq!(get(&r, "/_cat/shards/wide-*").status, 200);
    let (reply, asked) = sent(&r, || get(&r, "/_cat/shards/wide-*?h=index,store"));
    assert_eq!(reply.status, 400, "{}", reply.text());
    assert!(reply.text().contains("too_many_shards"), "{}", reply.text());
    assert_eq!(asked, [(S3Op::Get, 3), (S3Op::List, 1)], "{asked:?}");
    // Past 5,000 rows the table is refused rather than drawn, store or not.
    for n in 0..51 {
        index(&r, &format!("huge-{n:02}"), 100);
    }
    let huge = get(&r, "/_cat/shards/huge-*");
    assert_eq!(huge.status, 400, "{}", huge.text());
    assert!(
        huge.text().contains("more than 5000 shards"),
        "{}",
        huge.text()
    );
}
