//! The migration registry through a booted node's routes: a started run is
//! in its bucket before its record, a cursor walk over every bucket finds
//! it once, active while it runs and final once it ended, and each page of
//! the walk reads at most its bucket-page bound and lists nothing.

use oss_testkit::TempDir;

use super::anywhere::{boot_costed, cost_and_body, of};
use super::{boot, call, indices, json, wait_for};

const HELD: &str = r#"{"source":"src","target":"dst","wait_for_signal":"go"}"#;

/// Walks every bucket from the start; the entries for `id`, the counts
/// summed, the most reads one page made and the lists of the whole walk.
fn walk(node: &oss_node::boot::Node, id: &str) -> (Vec<serde_json::Value>, (u64, u64), (u64, u64)) {
    let mut found = Vec::new();
    let (mut active, mut ended, mut most, mut lists) = (0u64, 0u64, 0u64, 0u64);
    let mut cursor: Option<String> = None;
    let mut calls: u32 = 0;
    loop {
        let target = match &cursor {
            None => "/_serverless/migrations?size=1000".to_owned(),
            Some(c) => format!("/_serverless/migrations?size=1000&cursor={c}"),
        };
        let (status, counts, body) = cost_and_body(node, "GET", &target);
        assert_eq!(status, 200, "{body}");
        let gets = of(&counts, &["get", "get_range", "head"]);
        most = most.max(gets);
        lists = lists.saturating_add(of(&counts, &["list"]));
        let page: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(page["buckets"], 1024, "{page}");
        for entry in page["migrations"].as_array().expect("entries") {
            if entry["id"] == id {
                found.push(entry.clone());
            }
        }
        active = active.saturating_add(page["counts"]["active"].as_u64().expect("active"));
        ended = ended.saturating_add(page["counts"]["final"].as_u64().expect("final"));
        calls = calls.saturating_add(1);
        assert!(calls <= 1024, "the walk ends");
        match page["next_cursor"].as_str() {
            Some(next) => cursor = Some(next.to_owned()),
            None => break,
        }
    }
    (found, (active, ended), (most, lists))
}

#[test]
fn a_walk_finds_a_run_once_active_and_then_final() {
    let (_server, node) = boot_costed();
    indices(&node);
    let (empty, counts, _) = walk(&node, "m");
    assert!(empty.is_empty());
    assert_eq!(counts, (0, 0));

    let r = call(&node, "POST", "/_serverless/migrations/m", Some(HELD));
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&node, "m", "catching_up");
    let (found, counts, (most, lists)) = walk(&node, "m");
    let detail = "a page of the migration registry";
    oss_testkit::budget::check("migration.list.gets", most, detail);
    oss_testkit::budget::check("migration.list.lists", lists, detail);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0]["state"], "active");
    assert_eq!(found[0]["kind"], "migration");
    assert_eq!(found[0]["source"], "src");
    assert_eq!(found[0]["target"], "dst");
    assert_eq!(counts, (1, 0));
    assert!(most >= 16, "a page reads up to its bound: {most}");

    let c = call(&node, "POST", "/_serverless/migrations/m/_cancel", None);
    assert_eq!(c.status, 200, "{}", c.text());
    wait_for(&node, "m", "cancelled");
    let (found, counts, _) = walk(&node, "m");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0]["state"], "final");
    assert_eq!(counts, (0, 1));

    // A resume makes it active again, and it stays one entry.
    // The cancelled run frees its indices just after it records its end.
    let r = super::resume_when_free(&node, "m");
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&node, "m", "catching_up");
    let (found, counts, _) = walk(&node, "m");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0]["state"], "active");
    assert_eq!(counts, (1, 0));
    let c = call(&node, "POST", "/_serverless/migrations/m/_cancel", None);
    assert_eq!(c.status, 200, "{}", c.text());
    wait_for(&node, "m", "cancelled");
}

#[test]
fn a_bad_cursor_or_size_is_refused() {
    let dir = TempDir::new("migration-list-refusals");
    let node = boot(dir.path());
    for target in [
        "/_serverless/migrations?cursor=nope",
        "/_serverless/migrations?cursor=1024-0",
        "/_serverless/migrations?size=0",
        "/_serverless/migrations?size=1001",
        "/_serverless/migrations?size=many",
    ] {
        let r = call(&node, "GET", target, None);
        assert_eq!(r.status, 400, "{target}: {}", r.text());
    }
    let r = call(
        &node,
        "GET",
        "/_serverless/migrations?size=1&cursor=1023-0",
        None,
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let page = json(&r);
    assert!(page.get("next_cursor").is_none(), "the last bucket: {page}");
}

#[test]
fn a_start_whose_bucket_cannot_be_written_records_nothing() {
    use oss_blob::{BlobStore, FsStore};
    use oss_node::writer::migrate::bucket;
    let dir = TempDir::new("migration-bucket-first");
    let node = boot(dir.path());
    indices(&node);
    // The bucket of `m` holds a page no build reads.
    let store = FsStore::new(dir.path()).expect("opens");
    let count = bucket::count(&store, &bucket::migrations("")).expect("a count");
    let key = bucket::page_key(&bucket::migrations(""), bucket::bucket_of("m", count), 0);
    store.create_register(&key, b"not json").expect("writes");
    let r = call(&node, "POST", "/_serverless/migrations/m", Some(HELD));
    assert_eq!(r.status, 503, "{}", r.text());
    // The entry comes first: with no entry there is no record.
    let r = call(&node, "GET", "/_serverless/migrations/m", None);
    assert_eq!(r.status, 404, "{}", r.text());
}
