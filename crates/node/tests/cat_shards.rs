//! docs/specs/cat-shards: `_cat/shards` draws a started primary a live
//! shard from the index records alone, reads a shard's live commit only when
//! `store` is drawn, and refuses past its bounds before any read.

#[path = "cluster_support/mod.rs"]
mod cluster_support;

use cluster_support::{get, index, rig, sent};
use oss_blob::S3Op;
use oss_format::{
    FileLocation, ManifestEntry, ShardRef, encode_manifest, encode_manifest_with_docs,
};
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
    // Nothing published, so the count is 0; the default columns stay four.
    assert_eq!(get(&r, "/_cat/shards/docs?h=index,docs").text(), "docs 0\n");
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

/// Publishes one file of 10 bytes with `docs` live documents.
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
    assert_eq!(reply.text(), "0 7    10\n1 25   10\n2 null 10\n");
    assert!(asked.iter().all(|(op, _)| *op == S3Op::Get), "{asked:?}");
    // One read a shard serves both columns: the count of GETs is the same as
    // for `store` alone.
    let (_, store_only) = sent(&r, || get(&r, "/_cat/shards/logs?h=store"));
    assert_eq!(asked, store_only, "docs rides on the store read");
    // The aliases, and a sort by the count reading it though undrawn.
    assert_eq!(get(&r, "/_cat/shards/logs?h=d").text(), "7\n25\nnull\n");
    assert_eq!(get(&r, "/_cat/shards/logs?h=dc").text(), "7\n25\nnull\n");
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

#[test]
fn list_discovery_returns_the_stock_route_inventory() {
    let r = rig();
    let (reply, asked) = sent(&r, || get(&r, "/_list?format=json&pretty=true"));
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(
        reply.header("content-type"),
        Some("text/plain; charset=UTF-8")
    );
    assert_eq!(
        reply.text(),
        ":‑|\n/_list/indices\n/_list/indices/{index}\n/_list/shards\n/_list/shards/{index}\n"
    );
    assert!(asked.is_empty(), "{asked:?}");
    assert_eq!(get(&r, "/_list?help=true").status, 400);
}

#[test]
fn shard_list_resumes_inside_an_index_and_bounds_store_requests() {
    let r = rig();
    index(&r, "top-a", 2_500);
    index(&r, "top-b", 1);

    let (first, asked) = sent(&r, || get(&r, "/_list/shards/top-*?format=json&h=i,sh"));
    assert_eq!(first.status, 200, "{}", first.text());
    let first: serde_json::Value = serde_json::from_slice(&first.body).expect("first page");
    let rows = first["shards"].as_array().expect("shards");
    assert_eq!(rows.len(), 2_000);
    assert_eq!(rows.first().expect("first")["sh"], "0");
    assert_eq!(rows.last().expect("last")["sh"], "1999");
    assert_eq!(asked, [(S3Op::Get, 1), (S3Op::List, 1)], "{asked:?}");

    let next = first["next_token"].as_str().expect("more shards");
    let (second, asked) = sent(&r, || {
        get(
            &r,
            &format!("/_list/shards/top-*?format=json&h=i,sh&next_token={next}"),
        )
    });
    assert_eq!(second.status, 200, "{}", second.text());
    let second: serde_json::Value = serde_json::from_slice(&second.body).expect("second page");
    let rows = second["shards"].as_array().expect("shards");
    assert_eq!(rows.len(), 501);
    assert_eq!(rows.first().expect("first")["sh"], "2000");
    assert_eq!(rows.last().expect("last")["i"], "top-b");
    assert_eq!(asked, [(S3Op::Get, 2), (S3Op::List, 1)], "{asked:?}");
    assert!(second["next_token"].is_null());
}

#[test]
fn shard_list_validates_paging_and_renders_empty_targets_without_commit_reads() {
    let r = rig();
    for (query, reason) in [
        ("size=0", "size must be greater than zero"),
        ("size=1999", "size should at least be [2000]"),
        ("size=20001", "size should be less than [20000]"),
        ("sort=DESC", "value of sort can either be asc or desc"),
        ("next_token=bad", "Parameter [next_token] has been tainted"),
        (
            "local=bad",
            "Failed to parse value [bad] as only [true] or [false] are allowed.",
        ),
        (
            "cancel_after_time_interval=-2",
            "unit is missing or unrecognized",
        ),
        ("cluster_manager_timeout=bad", "failed to parse [bad]"),
        (
            "next_token=MHwwfC4u",
            "Parameter [next_token] has been tainted",
        ),
        (
            "sort=desc",
            "descending shard listings require explicitly named indices",
        ),
    ] {
        let (reply, asked) = sent(&r, || get(&r, &format!("/_list/shards?{query}")));
        assert_eq!(reply.status, 400, "{}", reply.text());
        assert!(reply.text().contains(reason), "{}", reply.text());
        assert!(asked.is_empty(), "{asked:?}");
    }
    let invalid = get(&r, "/_list/shards?size=bad");
    let invalid: serde_json::Value = serde_json::from_slice(&invalid.body).expect("error");
    assert_eq!(invalid["status"], 400);
    assert_eq!(
        invalid["error"]["reason"],
        "Failed to parse int parameter [size] with value [bad]"
    );
    assert_eq!(
        invalid["error"]["caused_by"]["type"],
        "number_format_exception"
    );
    assert_eq!(
        invalid["error"]["caused_by"]["reason"],
        "For input string: \"bad\""
    );
    let (bad_time, asked) = sent(&r, || {
        get(&r, "/_list/shards?cancel_after_time_interval=bad")
    });
    let time: serde_json::Value = serde_json::from_slice(&bad_time.body).expect("time error");
    assert_eq!(time["status"], 400);
    assert_eq!(
        time["error"]["caused_by"]["reason"],
        "For input string: \"ba\""
    );
    assert!(asked.is_empty(), "{asked:?}");
    let missing = get(&r, "/_list/shards/missing?format=json");
    assert_eq!(missing.status, 200, "{}", missing.text());
    let missing: serde_json::Value = serde_json::from_slice(&missing.body).expect("missing");
    assert_eq!(
        missing,
        serde_json::json!({"next_token": null, "shards": []})
    );
    let text = get(&r, "/_list/shards/missing");
    assert_eq!(text.text(), "next_token null\n");
}

#[test]
fn shard_list_sorts_named_indices_by_creation_and_meters_the_store_column() {
    let r = rig();
    for (name, created) in [("b-old", 10), ("a-new", 20)] {
        let uuid = format!("{name}-uuid");
        let mut record = oss_format::IndexRecord::new(name, &uuid, 1);
        record.created_at_millis = created;
        r.descriptors
            .create(&record, created, &mut vec![0; cluster_support::BUF])
            .expect("index");
    }
    publish(&r, "a-new", 0, &[17]);
    for (sort, expected) in [("asc", ["b-old", "a-new"]), ("desc", ["a-new", "b-old"])] {
        let (reply, asked) = sent(&r, || {
            get(
                &r,
                &format!(
                    "/_list/shards/a-new,b-old?format=json&h=index,store&bytes=b&sort={sort}&size=20000"
                ),
            )
        });
        assert_eq!(reply.status, 200, "{}", reply.text());
        let body: serde_json::Value = serde_json::from_slice(&reply.body).expect("page");
        assert_eq!(body["shards"][0]["index"], expected[0]);
        assert_eq!(body["shards"][1]["index"], expected[1]);
        assert!(body["next_token"].is_null());
        let new = if sort == "asc" { 1 } else { 0 };
        assert_eq!(body["shards"][new]["store"], "17");
        assert_eq!(asked, [(S3Op::Get, 4)], "{asked:?}");
    }
    index(&r, "wide", 101);
    let (oversized, asked) = sent(&r, || get(&r, "/_list/shards/wide?h=store"));
    assert_eq!(oversized.status, 400, "{}", oversized.text());
    assert!(
        oversized.text().contains("too_many_shards"),
        "{}",
        oversized.text()
    );
    assert_eq!(asked, [(S3Op::Get, 1)], "{asked:?}");
}

#[test]
fn shard_list_resumes_after_a_page_of_raw_keys_without_reading_alias_members() {
    let r = rig();
    let mut scratch = vec![0; cluster_support::BUF];
    for n in 0..256 {
        let name = format!("raw-{n:04}");
        r.descriptors
            .create_alias(
                &oss_format::AliasRecord::new(&name, &["missing"]),
                1,
                &mut scratch,
            )
            .expect("alias");
    }
    index(&r, "raw-z", 1);
    let (first, asked) = sent(&r, || get(&r, "/_list/shards/raw-*?format=json"));
    assert_eq!(first.status, 200, "{}", first.text());
    assert_eq!(asked, [(S3Op::Get, 256), (S3Op::List, 1)], "{asked:?}");
    let page: serde_json::Value = serde_json::from_slice(&first.body).expect("page");
    assert_eq!(page["shards"], serde_json::json!([]));
    let next = page["next_token"].as_str().expect("raw continuation");
    let (second, asked) = sent(&r, || {
        get(
            &r,
            &format!("/_list/shards/raw-*?format=json&next_token={next}"),
        )
    });
    assert_eq!(second.status, 200, "{}", second.text());
    assert_eq!(asked, [(S3Op::Get, 1), (S3Op::List, 1)], "{asked:?}");
    let page: serde_json::Value = serde_json::from_slice(&second.body).expect("page");
    assert_eq!(page["shards"][0]["index"], "raw-z");
    assert!(page["next_token"].is_null());
}

#[test]
fn shard_list_bounds_stale_alias_lookups_and_column_help_is_free() {
    let r = rig();
    let names: Vec<_> = (0..1_001).map(|n| format!("missing-{n:04}")).collect();
    let members: Vec<_> = names.iter().map(String::as_str).collect();
    r.descriptors
        .create_alias(
            &oss_format::AliasRecord::new("many", &members),
            1,
            &mut vec![0; cluster_support::BUF],
        )
        .expect("alias");
    let (denied, asked) = sent(&r, || get(&r, "/_list/shards/many?format=json"));
    assert_eq!(denied.status, 400, "{}", denied.text());
    assert!(denied.text().contains("too many index targets"));
    assert_eq!(asked, [(S3Op::Get, 1)], "{asked:?}");

    let (help, asked) = sent(&r, || get(&r, "/_list/shards?help=true"));
    assert_eq!(help.status, 200, "{}", help.text());
    assert!(help.text().contains("i,idx"));
    assert!(help.text().contains("shard state"));
    assert!(asked.is_empty(), "{asked:?}");
    let (help, asked) = sent(&r, || get(&r, "/_list/shards/many?help=true"));
    assert_eq!(help.status, 400, "{}", help.text());
    assert!(help.text().contains("unrecognized parameter: [index]"));
    assert!(asked.is_empty(), "{asked:?}");
}

#[test]
fn shard_list_reads_a_descriptor_above_the_legacy_cat_buffer() {
    use std::borrow::Cow;

    let r = cluster_support::rig_with_list_record_bytes(2 << 20);
    let mapping = format!(
        r#"{{"properties":{{}},"_meta":{{"padding":"{}"}}}}"#,
        "x".repeat(1 << 20)
    );
    let mut record = oss_format::IndexRecord::new("big-record", "big-record-uuid", 2);
    record.mapping = Some(Cow::Borrowed(&mapping));
    r.descriptors
        .create(&record, 1, &mut vec![0; 2 << 20])
        .expect("index");
    for (path, requests) in [
        ("/_list/shards/big-record?format=json", vec![(S3Op::Get, 1)]),
        (
            "/_list/shards/big-*?format=json",
            vec![(S3Op::Get, 1), (S3Op::List, 1)],
        ),
    ] {
        let (reply, asked) = sent(&r, || get(&r, path));
        assert_eq!(reply.status, 200, "{path}: {}", reply.text());
        assert_eq!(asked, requests, "{path}: {asked:?}");
        let body: serde_json::Value = serde_json::from_slice(&reply.body).expect("page");
        assert_eq!(body["shards"].as_array().expect("shards").len(), 2);
    }
}

#[test]
fn shard_list_accepts_an_index_query_selector_with_path_precedence() {
    let r = rig();
    index(&r, "one", 1);
    index(&r, "two", 1);
    for path in [
        "/_list/shards?index=one&format=json&h=index&local=false&cancel_after_time_interval=-1",
        "/_list/shards/one?index=two&format=json&h=index",
    ] {
        let (reply, asked) = sent(&r, || get(&r, path));
        assert_eq!(reply.status, 200, "{path}: {}", reply.text());
        let body: serde_json::Value = serde_json::from_slice(&reply.body).expect("page");
        assert_eq!(body["shards"], serde_json::json!([{"index":"one"}]));
        assert_eq!(asked, [(S3Op::Get, 1)], "{asked:?}");
    }
}

#[test]
fn named_shard_pages_expand_aliases_once_and_resume_after_earlier_indices() {
    let r = rig();
    index(&r, "app-a", 1);
    index(&r, "app-b", 2_500);
    let mut scratch = vec![0; cluster_support::BUF];
    for name in ["full", "twin"] {
        r.descriptors
            .create_alias(
                &oss_format::AliasRecord::new(name, &["app-a", "app-b"]),
                1,
                &mut scratch,
            )
            .expect("alias");
    }
    let path = "/_list/shards/app-a,app-a,ful*,ful*,twin?format=json&h=index,shard";
    let (first, asked) = sent(&r, || get(&r, path));
    assert_eq!(first.status, 200, "{}", first.text());
    assert_eq!(asked, [(S3Op::Get, 4), (S3Op::List, 1)], "{asked:?}");
    let first: serde_json::Value = serde_json::from_slice(&first.body).expect("first page");
    let rows = first["shards"].as_array().expect("shards");
    assert_eq!(rows.len(), 2_000);
    assert_eq!(rows[0]["index"], "app-a");
    assert_eq!(rows[1999]["shard"], "1998");

    let next = first["next_token"].as_str().expect("continuation");
    let (second, asked) = sent(&r, || get(&r, &format!("{path}&next_token={next}")));
    assert_eq!(second.status, 200, "{}", second.text());
    assert_eq!(asked, [(S3Op::Get, 4), (S3Op::List, 1)], "{asked:?}");
    let second: serde_json::Value = serde_json::from_slice(&second.body).expect("second page");
    let rows = second["shards"].as_array().expect("remaining shards");
    assert_eq!(rows.len(), 501);
    assert_eq!(
        rows[0],
        serde_json::json!({"index": "app-b", "shard": "1999"})
    );
    assert_eq!(rows[500]["shard"], "2499");
    assert!(second["next_token"].is_null());

    let (invalid, asked) = sent(&r, || get(&r, "/_list/shards/app-*,t*in?format=json"));
    assert_eq!(invalid.status, 400);
    assert!(invalid.text().contains("only a trailing wildcard"));
    assert_eq!(asked, [(S3Op::List, 1)]);
}

#[test]
fn an_alias_at_the_member_limit_is_rejected_before_reading_its_members() {
    let r = rig();
    let names: Vec<_> = (0..1_000).map(|n| format!("missing-{n:04}")).collect();
    let members: Vec<_> = names.iter().map(String::as_str).collect();
    r.descriptors
        .create_alias(
            &oss_format::AliasRecord::new("full", &members),
            1,
            &mut vec![0; cluster_support::BUF],
        )
        .expect("alias");
    let (refused, asked) = sent(&r, || get(&r, "/_list/shards/full?format=json"));
    assert_eq!(refused.status, 400, "{}", refused.text());
    assert!(refused.text().contains("too many index targets"));
    assert_eq!(asked, [(S3Op::Get, 1)], "{asked:?}");
}
