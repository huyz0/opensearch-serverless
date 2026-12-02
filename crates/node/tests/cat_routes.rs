//! docs/specs/node-cluster-routes: the cat and list index tables over REST.

#[path = "cluster_support/mod.rs"]
mod cluster_support;

use cluster_support::{call, get, index, rig, sent};
use oss_blob::S3Op;
use oss_format::{
    AliasRecord, FileLocation, IndexRecord, ManifestEntry, ShardRef, encode_manifest,
};
use oss_meta::{DeleteMode, DescriptorStore};
use oss_testkit::budget;
use std::sync::Arc;

#[test]
fn cat_indices_answers_names_lists_and_prefixes_and_refuses_paging() {
    let r = rig();
    for (name, shards) in [("logs-a", 2), ("logs-b", 1), ("docs", 3)] {
        index(&r, name, shards);
    }
    let all = get(&r, "/_cat/indices");
    assert_eq!(all.status, 200, "{}", all.text());
    assert_eq!(
        all.text(),
        "green open docs   docs-uuid   3 0 1\ngreen open logs-a logs-a-uuid 2 0 1\ngreen open logs-b logs-b-uuid 1 0 1\n"
    );
    let prefix = get(&r, "/_cat/indices/logs-*?format=json");
    assert_eq!(
        prefix.text(),
        r#"[{"health":"green","status":"open","index":"logs-a","uuid":"logs-a-uuid","pri":"2","rep":"0","mapping_version":"1"},{"health":"green","status":"open","index":"logs-b","uuid":"logs-b-uuid","pri":"1","rep":"0","mapping_version":"1"}]"#
    );
    assert_eq!(
        get(&r, "/_cat/indices/docs,logs-b?v=true").text(),
        "health status index  uuid        pri rep mapping_version\ngreen  open   docs   docs-uuid   3   0   1\ngreen  open   logs-b logs-b-uuid 1   0   1\n"
    );
    assert_eq!(get(&r, "/_cat/indices/zzz-*").text(), "");
    let absent = get(&r, "/_cat/indices/docs,nope");
    assert_eq!(absent.status, 404, "{}", absent.text());
    assert!(
        absent.text().contains(
            r#""type":"index_not_found_exception","reason":"no such index [nope]","index":"nope""#
        ),
        "{}",
        absent.text()
    );
    for target in ["/_cat/indices?size=2", "/_cat/indices?next_token=x"] {
        let reply = get(&r, target);
        assert_eq!(reply.status, 400, "{target}: {}", reply.text());
        assert!(reply.text().contains("_cat/indices is not paginated"));
    }
}

#[test]
fn a_prefix_past_the_pattern_cap_is_refused_rather_than_cut() {
    let r = rig();
    for n in 0..1_001 {
        index(&r, &format!("many-{n:04}"), 1);
    }
    let reply = get(&r, "/_cat/indices/many-*");
    assert_eq!(reply.status, 400, "{}", reply.text());
    assert!(
        reply.text().contains("too_many_indices"),
        "{}",
        reply.text()
    );
}

#[test]
fn list_indices_pages_in_name_order_and_the_token_resumes() {
    let r = rig();
    for name in ["a1", "a2", "a3", "a4", "a5", "b1"] {
        index(&r, name, 1);
    }
    let mut seen = Vec::new();
    let mut target = "/_list/indices/a*?size=2&format=json".to_owned();
    let mut pages = 0;
    loop {
        let reply = get(&r, &target);
        assert_eq!(reply.status, 200, "{}", reply.text());
        let text = reply.text();
        pages += 1;
        for part in text.split("\"index\":\"").skip(1) {
            seen.push(part.split('"').next().expect("name").to_owned());
        }
        let token = text
            .split("\"next_token\":")
            .nth(1)
            .expect("a token member")
            .split([',', '}'])
            .next()
            .expect("value")
            .trim_matches('"')
            .to_owned();
        if token == "null" {
            break;
        }
        target = format!("/_list/indices/a*?size=2&format=json&next_token={token}");
    }
    assert_eq!(seen, ["a1", "a2", "a3", "a4", "a5"]);
    assert_eq!(pages, 3);

    let first = get(&r, "/_list/indices/a*?size=2");
    assert!(
        first.text().contains("\nnext_token ") && !first.text().contains("next_token null"),
        "{}",
        first.text()
    );

    let named = get(&r, "/_list/indices/a1,b1?format=json").text();
    assert!(
        named.starts_with(r#"{"next_token":null,"indices":["#),
        "{named}"
    );
    let bare = get(&r, "/_list/indices?format=json").text();
    assert!(bare.contains("\"b1\""), "{bare}");
}

#[test]
fn list_indices_refuses_what_plan_refuses() {
    let r = rig();
    index(&r, "a1", 1);
    for (target, words) in [
        (
            "/_list/indices?size=abc",
            "size must be a number, got [abc]",
        ),
        (
            "/_list/indices?size=0",
            "size must be between 1 and [5000], got [0]",
        ),
        (
            "/_list/indices?size=5001",
            "size must be between 1 and [5000], got [5001]",
        ),
        (
            "/_list/indices/a1,b1?next_token=x",
            "next_token resumes a walk over one prefix pattern",
        ),
        (
            "/_list/indices/a*?next_token=!!!",
            "Parameter [next_token] has been tainted",
        ),
    ] {
        let reply = get(&r, target);
        assert_eq!(reply.status, 400, "{target}: {}", reply.text());
        assert!(reply.text().contains(words), "{target}: {}", reply.text());
    }
    assert_eq!(get(&r, "/_list/indices?s=index").status, 501);
}

#[test]
fn requests_are_what_the_spec_says() {
    let r = rig();
    index(&r, "logs", 1);
    index(&r, "docs", 1);
    let (_, read) = sent(&r, || get(&r, "/_cluster/settings"));
    assert_eq!(read, [(S3Op::Get, 1)], "a settings read");
    let (_, write) = sent(&r, || {
        call(
            &r,
            "PUT",
            "/_cluster/settings",
            Some(r#"{"persistent":{"a":"b"}}"#),
        )
    });
    assert_eq!(write, [(S3Op::Get, 1), (S3Op::Put, 1)], "a settings update");
    let (_, refused) = sent(&r, || {
        call(
            &r,
            "PUT",
            "/_cluster/settings",
            Some(r#"{"transient":{"a":"b"}}"#),
        )
    });
    assert!(refused.is_empty(), "{refused:?}");
    let (_, unscoped) = sent(&r, || get(&r, "/_cluster/health"));
    assert!(unscoped.is_empty(), "{unscoped:?}");
    let (_, named) = sent(&r, || get(&r, "/_cat/indices/logs,docs"));
    assert_eq!(named, [(S3Op::Get, 2)], "a cat of two names");
}

#[test]
fn an_alias_stands_for_its_members_each_listed_once() {
    let r = rig();
    for name in ["logs-a", "logs-b", "other"] {
        index(&r, name, 1);
    }
    r.descriptors
        .create_alias(
            &AliasRecord::new("al", &["logs-a", "logs-b"]),
            1,
            &mut vec![0u8; cluster_support::BUF],
        )
        .expect("alias");
    let row = |n: &str| format!("green open {n} {n}-uuid 1 0 1\n");
    let names = |target: &str| {
        get(&r, &format!("{target}?h=index"))
            .text()
            .lines()
            .map(|l| l.split(' ').next().unwrap_or_default().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(names("/_cat/indices/al"), ["logs-a", "logs-b"]);
    // A member also named is one row, the name's own, so the alias adds only the rest.
    assert_eq!(names("/_cat/indices/al,logs-a"), ["logs-b", "logs-a"]);
    assert_eq!(names("/_cat/indices/logs-b,al"), ["logs-b", "logs-a"]);
    assert_eq!(names("/_cat/indices/al,al"), ["logs-a", "logs-b"]);
    assert!(
        get(&r, "/_cat/indices/logs-b,al")
            .text()
            .contains(&row("logs-a"))
    );
}

#[test]
fn a_pattern_skips_a_deleted_name_and_a_name_asked_for_is_refused() {
    let r = rig();
    index(&r, "gone", 1);
    index(&r, "gone-too", 1);
    let marking = DescriptorStore::new(Arc::clone(&r.store), "", DeleteMode::Tombstone)
        .expect("tombstoning store");
    let mut buf = vec![0u8; cluster_support::BUF];
    let generation = marking
        .resolve("gone", &mut buf)
        .expect("resolved")
        .generation;
    assert!(
        marking
            .delete_if_unchanged("gone", generation, 1_000)
            .expect("deleted")
    );
    // The tombstone is listed under the prefix but is no index: the pattern drops it.
    let by_pattern = get(&r, "/_cat/indices/gone*");
    assert_eq!(by_pattern.status, 200, "{}", by_pattern.text());
    assert_eq!(
        by_pattern.text(),
        "green open gone-too gone-too-uuid 1 0 1\n"
    );
    let by_name = get(&r, "/_cat/indices/gone");
    assert_eq!(by_name.status, 404, "{}", by_name.text());
}

#[test]
fn cat_health_is_one_row_in_text_or_json() {
    let r = rig();
    let text = get(&r, "/_cat/health?ts=false");
    assert_eq!(text.status, 200);
    assert_eq!(
        text.text(),
        "test-cluster green 3 3 false - - 0 0 0 0 - 100.0%\n"
    );
    let stamped = get(&r, "/_cat/health");
    let cells: Vec<String> = stamped
        .text()
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    assert_eq!(cells.len(), 15, "{}", stamped.text());
    assert!(
        cells[0].parse::<u64>().is_ok_and(|e| e > 1_700_000_000),
        "{}",
        cells[0]
    );
    assert_eq!(cells[1].len(), 8, "{}", cells[1]);
    assert!(
        text.header("content-type")
            .is_some_and(|t| t.starts_with("text/plain")),
        "{:?}",
        text.header("content-type")
    );
    assert!(get(&r, "/_cat/health?v=true&ts=false").text().starts_with(
        "cluster      status node.total node.data discovered_cluster_manager shards pri "
    ));
    // The cat route names no index, so it counts no shard.
    let by_index = get(&r, "/_cat/health/logs");
    assert_eq!(by_index.status, 400, "{}", by_index.text());
    let named = get(&r, "/_cat/health?format=json&ts=false");
    assert_eq!(
        named.text(),
        r#"[{"cluster":"test-cluster","status":"green","node.total":"3","node.data":"3","discovered_cluster_manager":"false","shards":"-","pri":"-","relo":"0","init":"0","unassign":"0","pending_tasks":"0","max_task_wait_time":"-","active_shards_percent":"100.0%"}]"#
    );
    assert!(
        named
            .header("content-type")
            .is_some_and(|t| t.starts_with("application/json"))
    );
    assert_eq!(get(&r, "/_cat/health?h=status").text(), "green\n");
    assert_eq!(get(&r, "/_cat/health?s=status").status, 200);
}

// docs/specs/cat-columns AC-4
#[test]
fn the_cat_tables_take_h_and_s_and_a_list_walk_refuses_s() {
    let r = rig();
    for (name, shards) in [("logs-a", 2), ("logs-b", 1), ("docs", 3)] {
        index(&r, name, shards);
    }
    let picked = get(&r, "/_cat/indices?h=i,p,h&s=p:desc&v");
    assert_eq!(picked.status, 200, "{}", picked.text());
    assert_eq!(
        picked.text(),
        "i      p h\ndocs   3 green\nlogs-a 2 green\nlogs-b 1 green\n"
    );
    let unknown = get(&r, "/_cat/indices?s=nope");
    assert_eq!(unknown.status, 400, "{}", unknown.text());
    assert!(
        unknown
            .text()
            .contains("Unable to sort by unknown sort key `nope`"),
        "{}",
        unknown.text()
    );
    assert_eq!(
        get(&r, "/_list/indices?h=index").text(),
        "docs\nlogs-a\nlogs-b\nnext_token null\n"
    );
    assert_eq!(get(&r, "/_list/indices?s=index").status, 501);
    assert_eq!(
        get(&r, "/_cat/indices?health=green&h=i").text(),
        "docs\nlogs-a\nlogs-b\n"
    );
    assert_eq!(get(&r, "/_cat/indices?health=yellow").text(), "");
    assert_eq!(get(&r, "/_cat/indices?health=blue").status, 400);
    assert_eq!(
        get(&r, "/_cat/health?h=st,t,cluster&ts=false").text(),
        "green - test-cluster\n"
    );
    let stamped = get(&r, "/_cat/health?h=t");
    assert!(
        stamped
            .text()
            .trim()
            .parse::<u64>()
            .is_ok_and(|e| e > 1_700_000_000),
        "{}",
        stamped.text()
    );
}

/// Publishes shard `shard` of `name`'s commit as files of `lengths`.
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
fn the_size_columns_sum_each_live_commit_when_asked_and_cost_a_get_a_shard() {
    let r = rig();
    index(&r, "logs", 2);
    publish(&r, "logs", 0, &[1000]);
    publish(&r, "logs", 1, &[2000, 48]);
    // Nothing published: an empty index.
    index(&r, "docs", 1);
    // A shard whose commit does not read: the row is null, never short.
    index(&r, "torn", 2);
    publish(&r, "torn", 0, &[5]);
    put_register(&r, "torn", 1, b"not a manifest");
    let (_, two) = sent(&r, || get(&r, "/_cat/indices/logs,docs?h=index,ss"));
    assert!(two.iter().all(|(op, _)| *op == S3Op::Get), "{two:?}");
    budget::check(
        "cat.store_size.requests",
        two.iter().map(|(_, n)| n).sum(),
        "two indices of three shards",
    );
    let (reply, read) = sent(&r, || {
        get(
            &r,
            "/_cat/indices/logs,docs,torn?h=index,store.size,pri.store.size",
        )
    });
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(
        reply.text(),
        "logs 2.9kb 2.9kb\ndocs 0b    0b\ntorn null  null\n"
    );
    assert_eq!(
        read,
        [(S3Op::Get, 3 + 5)],
        "a GET an index and a GET a shard"
    );
    let bytes = get(&r, "/_cat/indices/logs?h=i,ss&bytes=b&format=json");
    assert_eq!(bytes.text(), r#"[{"i":"logs","ss":"3048"}]"#);
    let (plain, read) = sent(&r, || get(&r, "/_cat/indices/logs,docs"));
    assert!(!plain.text().contains("kb"), "{}", plain.text());
    assert_eq!(
        read,
        [(S3Op::Get, 2)],
        "no shard read unless a size is drawn"
    );
    let unit = get(&r, "/_cat/indices/logs?h=ss&bytes=kib");
    assert_eq!(unit.status, 400, "{}", unit.text());
    // A unit is checked only when a size is drawn.
    let undrawn = get(&r, "/_cat/indices/logs?h=index&bytes=kib");
    assert_eq!(undrawn.text(), "logs\n");
    // A page of the walk draws the sizes too.
    assert_eq!(
        get(&r, "/_list/indices?h=index,ss").text(),
        "docs 0b\nlogs 2.9kb\ntorn null\nnext_token null\n"
    );
}

#[test]
fn an_index_laid_out_in_units_sums_its_live_units_alone() {
    let r = rig();
    // Live units 1 and 3 of a two-shard index, not the shards 0 and 1.
    let layout = br#"{"mode":"adaptive","declared_shards":2,"next_unit_id":4,"units":[{"id":3,"first":"8000000000000000","last":"ffffffffffffffff"},{"id":1,"first":"0","last":"7fffffffffffffff"}]}"#;
    for (name, layout) in [("split", &layout[..]), ("garbled", &b"{}"[..])] {
        let uuid = format!("{name}-uuid");
        let record = IndexRecord {
            unit_layout: Some(layout),
            ..IndexRecord::new(name, &uuid, 2)
        };
        r.descriptors
            .create(&record, 1, &mut vec![0u8; 1 << 16])
            .expect("created");
    }
    // A retired unit's stale commit, never summed.
    publish(&r, "split", 0, &[5]);
    publish(&r, "split", 1, &[1000]);
    publish(&r, "split", 3, &[24]);
    let (reply, read) = sent(&r, || get(&r, "/_cat/indices/split?h=index,ss&bytes=b"));
    assert_eq!(reply.text(), "split 1024\n");
    assert_eq!(read, [(S3Op::Get, 3)], "a GET a live unit");
    // A layout that does not read lists no unit: null, nothing read.
    let (reply, read) = sent(&r, || get(&r, "/_cat/indices/garbled?h=index,ss"));
    assert_eq!(reply.text(), "garbled null\n");
    assert_eq!(read, [(S3Op::Get, 1)], "no shard read");
}

#[test]
fn the_size_columns_are_refused_past_their_shard_bound_before_any_read() {
    let r = rig();
    index(&r, "big-a", 60);
    index(&r, "big-b", 41);
    let (reply, read) = sent(&r, || get(&r, "/_cat/indices/big-*?h=index,ss"));
    assert_eq!(reply.status, 400, "{}", reply.text());
    assert!(reply.text().contains("too_many_shards"), "{}", reply.text());
    budget::check(
        "cat.store_size_refused.requests",
        read.iter().map(|(_, n)| n).sum(),
        "two indices past the bound",
    );
    let under = get(&r, "/_cat/indices/big-a?h=index,ss");
    assert_eq!(under.status, 200, "{}", under.text());
    assert_eq!(under.text(), "big-a 0b\n");
    // At the bound exactly, the table is drawn.
    index(&r, "edge", 40);
    let at = get(&r, "/_cat/indices/big-a,edge?h=index,ss");
    assert_eq!(at.status, 200, "{}", at.text());
}

#[test]
fn a_sort_by_size_orders_bytes_and_reads_the_sizes_it_sorts_by() {
    let r = rig();
    for (name, lengths) in [("a", vec![10]), ("b", vec![3000]), ("c", vec![5 << 20])] {
        index(&r, name, 1);
        publish(&r, name, 0, &lengths);
    }
    let desc = get(
        &r,
        "/_cat/indices/a,b,c?h=index,ss,pri.store.size&s=store.size:desc",
    );
    assert_eq!(desc.status, 200, "{}", desc.text());
    assert_eq!(desc.text(), "c 5mb   5mb\nb 2.9kb 2.9kb\na 10b   10b\n");
    // A sort by size the table does not draw still reads the sizes.
    let (hidden, read) = sent(&r, || get(&r, "/_cat/indices/a,b,c?h=index&s=ss"));
    assert_eq!(hidden.text(), "a\nb\nc\n");
    assert_eq!(read, [(S3Op::Get, 6)], "{read:?}");
    let (by_name, read) = sent(&r, || get(&r, "/_cat/indices/c,b,a?h=index&s=index:desc"));
    assert_eq!(by_name.text(), "c\nb\na\n");
    assert_eq!(read, [(S3Op::Get, 3)], "no size read for a sort by name");
}
