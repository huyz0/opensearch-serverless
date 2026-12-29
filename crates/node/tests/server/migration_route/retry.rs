//! docs/specs/index-migration AC-14 through a booted node's routes: a run
//! that failed for a reason that may pass is resumed on its own
//! once its wait passes, at most `serverless.migration.max_attempts` times;
//! a cancel ends a run waiting to be resumed at once, and none is resumed
//! when the setting is 0.

use std::time::{Duration, Instant};

use oss_blob::FsStore;
use oss_node::boot::Node;
use oss_node::writer::migrate::{bucket, record};
use oss_testkit::TempDir;

use super::adopt::boot_fast;

use super::{alias_members, boot, call, count, indices, json, wait_for};

fn settings(node: &Node, body: &str) {
    let r = call(node, "PUT", "/_cluster/settings", Some(body));
    assert_eq!(r.status, 200, "{}", r.text());
}

/// The record of `id` once `done` holds for it, within 180 s: a resumed
/// run copies again, one document a bulk.
pub(super) fn wait_until(
    node: &Node,
    id: &str,
    done: impl Fn(&serde_json::Value) -> bool,
) -> serde_json::Value {
    let started = Instant::now();
    loop {
        let r = call(node, "GET", &format!("/_serverless/migrations/{id}"), None);
        assert_eq!(r.status, 200, "{}", r.text());
        let record = json(&r);
        if done(&record) {
            return record;
        }
        assert!(
            started.elapsed() < Duration::from_secs(180),
            "still {record}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The registry's count of entries in `state`, over a whole walk.
fn listed(node: &Node, state: &str) -> u64 {
    let mut total = 0u64;
    let mut cursor = String::new();
    loop {
        let target = if cursor.is_empty() {
            "/_serverless/migrations".to_owned()
        } else {
            format!("/_serverless/migrations?cursor={cursor}")
        };
        let r = call(node, "GET", &target, None);
        assert_eq!(r.status, 200, "{}", r.text());
        let page = json(&r);
        total = page["counts"][state]
            .as_u64()
            .map_or(total, |n| total.saturating_add(n));
        match page["next_cursor"].as_str() {
            Some(next) => next.clone_into(&mut cursor),
            None => return total,
        }
    }
}

fn waiting(record: &serde_json::Value) -> bool {
    record["phase"] == "failed" && record["retry_at_millis"].is_u64()
}

/// A copy that writes its target one document a bulk, so the node's log
/// passes 64 blobs before the copy ends: a failure that may pass.
const SHORT_PIN: &str = r#"{"persistent":{"serverless.migration.max_pinned_blobs":64,"serverless.migration.bulk_docs":1}}"#;

/// What [`SHORT_PIN`] set, back at its default.
const LONG_PIN: &str = r#"{"persistent":{"serverless.migration.max_pinned_blobs":null,"serverless.migration.bulk_docs":null}}"#;

/// `src` and `dst` as [`indices`] makes them, and 120 documents more in
/// `src`, tenant c.
fn loaded(node: &Node) {
    indices(node);
    let mut bulk = String::new();
    for n in 30..150 {
        bulk.push_str(&format!(
            "{{\"index\":{{\"_index\":\"src\",\"_id\":\"d{n}\"}}}}\n{{\"tenant\":\"c\",\"body\":\"x\"}}\n"
        ));
    }
    let r = call(node, "POST", "/_bulk?refresh=true", Some(&bulk));
    assert_eq!(json(&r)["errors"], false, "{}", r.text());
}

#[test]
fn a_run_that_failed_for_a_passing_reason_is_resumed_on_its_own() {
    let dir = TempDir::new("migration-retry");
    let node = boot(dir.path());
    loaded(&node);
    settings(
        &node,
        r#"{"persistent":{"serverless.migration.retry_millis":2000,"serverless.migration.max_attempts":3}}"#,
    );
    settings(&node, SHORT_PIN);
    let r = call(
        &node,
        "POST",
        "/_serverless/migrations/r",
        Some(r#"{"source":"src","target":"dst"}"#),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let failed = wait_until(&node, "r", waiting);
    assert!(
        failed["reason"]
            .as_str()
            .is_some_and(|w| w.contains("serverless.migration.max_pinned_blobs")),
        "{failed}"
    );
    assert!(failed.get("attempts").is_none(), "{failed}");
    // Still active in the registry while it waits.
    assert_eq!(listed(&node, "active"), 1);
    settings(&node, LONG_PIN);
    let done = wait_until(&node, "r", |r| r["phase"] == "cut_over");
    assert_eq!(done["attempts"], 1, "{done}");
    assert!(done.get("retry_at_millis").is_none(), "{done}");
    assert_eq!(alias_members(&node), ["dst"]);
    assert_eq!(count(&node, "dst", "{}"), 150, "{done}");
}

#[test]
fn a_run_is_resumed_at_most_max_attempts_times() {
    let dir = TempDir::new("migration-retry-cap");
    let node = boot(dir.path());
    loaded(&node);
    settings(
        &node,
        r#"{"persistent":{"serverless.migration.retry_millis":100,"serverless.migration.max_attempts":2}}"#,
    );
    settings(&node, SHORT_PIN);
    let body = r#"{"source":"src","target":"dst"}"#;
    let r = call(&node, "POST", "/_serverless/migrations/r", Some(body));
    assert_eq!(r.status, 200, "{}", r.text());
    let last = wait_until(&node, "r", |r| r["phase"] == "failed" && !waiting(r));
    assert_eq!(last["attempts"], 2, "{last}");
    // A resume asked for starts the count again. The run frees its
    // indices as its thread ends, just after it records its end: a resume
    // in between is refused 409 and asked again.
    settings(&node, LONG_PIN);
    let r = super::resume_when_free(&node, "r");
    assert_eq!(r.status, 200, "{}", r.text());
    let done = wait_for(&node, "r", "cut_over");
    assert!(done.get("attempts").is_none(), "{done}");
}

#[test]
fn a_cancel_ends_a_run_waiting_to_be_resumed() {
    let dir = TempDir::new("migration-retry-cancel");
    let node = boot(dir.path());
    loaded(&node);
    settings(
        &node,
        r#"{"persistent":{"serverless.migration.retry_millis":600000}}"#,
    );
    settings(&node, SHORT_PIN);
    let body = r#"{"source":"src","target":"dst"}"#;
    let r = call(&node, "POST", "/_serverless/migrations/r", Some(body));
    assert_eq!(r.status, 200, "{}", r.text());
    wait_until(&node, "r", waiting);
    let c = call(&node, "POST", "/_serverless/migrations/r/_cancel", None);
    assert_eq!(c.status, 200, "{}", c.text());
    let ended = wait_until(&node, "r", |r| r["phase"] == "cancelled");
    assert!(ended.get("retry_at_millis").is_none(), "{ended}");
    let again = call(&node, "POST", "/_serverless/migrations/r/_cancel", None);
    assert_eq!(again.status, 409, "{}", again.text());
    assert_eq!(listed(&node, "final"), 1);
}

#[test]
fn no_run_is_resumed_on_its_own_at_zero_attempts() {
    let dir = TempDir::new("migration-retry-off");
    let node = boot(dir.path());
    loaded(&node);
    settings(
        &node,
        r#"{"persistent":{"serverless.migration.max_attempts":0}}"#,
    );
    settings(&node, SHORT_PIN);
    let body = r#"{"source":"src","target":"dst"}"#;
    let r = call(&node, "POST", "/_serverless/migrations/r", Some(body));
    assert_eq!(r.status, 200, "{}", r.text());
    let failed = wait_until(&node, "r", |r| r["phase"] == "failed");
    assert!(failed.get("retry_at_millis").is_none(), "{failed}");
    assert!(failed.get("attempts").is_none(), "{failed}");
}

#[test]
fn a_cancel_asked_before_a_passing_failure_is_honoured() {
    let dir = TempDir::new("migration-retry-asked");
    let node = boot(dir.path());
    loaded(&node);
    settings(
        &node,
        r#"{"persistent":{"serverless.migration.retry_millis":100}}"#,
    );
    settings(&node, SHORT_PIN);
    let body = r#"{"source":"src","target":"dst"}"#;
    let r = call(&node, "POST", "/_serverless/migrations/r", Some(body));
    assert_eq!(r.status, 200, "{}", r.text());
    // Asked while the first shard is copied, one document a bulk, before
    // the pin fails it.
    let c = call(&node, "POST", "/_serverless/migrations/r/_cancel", None);
    assert_eq!(c.status, 200, "{}", c.text());
    let ended = wait_until(&node, "r", |r| {
        matches!(r["phase"].as_str(), Some("cancelled" | "cut_over")) || waiting(r)
    });
    assert_eq!(ended["phase"], "cancelled", "{ended}");
    std::thread::sleep(Duration::from_secs(1));
    let still = call(&node, "GET", "/_serverless/migrations/r", None);
    assert!(
        still.text().contains(r#""phase":"cancelled""#),
        "{}",
        still.text()
    );
}

/// Of `ids`, the first whose registry bucket `owner` takes over when the
/// members are n1 and n2.
pub(super) fn owned_by<'a>(ids: &[&'a str], owner: &str) -> &'a str {
    let lease = |node: &str| {
        let mut l = oss_format::NodeLease::new(node, "p", "127.0.0.1:9300", 0);
        l.set_roles(["ingest".to_owned()]);
        l
    };
    let live = [lease("n1"), lease("n2")];
    ids.iter()
        .copied()
        .find(|id| {
            let b = bucket::bucket_of(id, 1024);
            oss_cluster::placement::reapers_for(&format!("migration-bucket-{b}"), live.iter(), 1)
                == [owner]
        })
        .expect("an id n2 owns")
}

#[test]
fn a_waiting_run_whose_node_is_gone_is_resumed_by_its_source_writer() {
    let dir = TempDir::new("migration-retry-remote");
    let n1 = boot_fast(dir.path(), "n1");
    let one = r#"{"settings":{"number_of_shards":1},"mappings":{"properties":{"tenant":{"type":"keyword"}}}}"#;
    for index in ["one", "dst1"] {
        let r = call(&n1, "PUT", &format!("/{index}"), Some(one));
        assert_eq!(r.status, 200, "{}", r.text());
    }
    let r = call(
        &n1,
        "POST",
        "/_bulk?refresh=true",
        Some("{\"index\":{\"_index\":\"one\",\"_id\":\"a\"}}\n{\"tenant\":\"a\"}\n"),
    );
    assert_eq!(json(&r)["errors"], false, "{}", r.text());
    // A run n2 takes over, as the owner of its bucket, and n1 writes.
    let id = owned_by(&["w0", "w1", "w2", "w3", "w4", "w5", "w6", "w7"], "n2");
    let body = r#"{"source":"one","target":"dst1","wait_for_signal":"go"}"#;
    let r = call(
        &n1,
        "POST",
        &format!("/_serverless/migrations/{id}"),
        Some(body),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&n1, id, "catching_up");
    let c = call(
        &n1,
        "POST",
        &format!("/_serverless/migrations/{id}/_cancel"),
        None,
    );
    assert_eq!(c.status, 200, "{}", c.text());
    wait_for(&n1, id, "cancelled");
    // As a run of n2's that failed and waits, n2's process now gone.
    let store = FsStore::new(dir.path()).expect("opens");
    let (mut was, at) = record::read(&store, "", id)
        .expect("reads")
        .expect("the run");
    was.phase = record::Phase::Failed;
    was.reason = Some("[one][0] was let go".to_owned());
    was.retry_at_millis = Some(0);
    was.node = Some("n2".to_owned());
    was.ephemeral = Some("gone".to_owned());
    was.cancel_requested = false;
    assert!(
        record::swap(&store, "", at, &was)
            .expect("writes")
            .is_some()
    );
    let e = bucket::Entry {
        id: id.to_owned(),
        kind: bucket::Kind::Migration,
        source: was.source.clone(),
        target: was.target.clone(),
        state: bucket::State::Active,
        started_millis: was.started_millis,
        runner: Some(("n2".to_owned(), "gone".to_owned())),
    };
    bucket::put(&store, &bucket::migrations(""), 1024, &e).expect("put");

    let _n2 = boot_fast(dir.path(), "n2");
    let resumed = wait_until(&n1, id, |r| r["phase"] == "catching_up");
    assert_eq!(resumed["node"], "n1", "{resumed}");
    assert_eq!(resumed["attempts"], 1, "{resumed}");
    let s = call(
        &n1,
        "POST",
        &format!("/_serverless/migrations/{id}/_signal/go"),
        None,
    );
    assert_eq!(s.status, 200, "{}", s.text());
    wait_for(&n1, id, "cut_over");
}

/// What a resume costs on its node, before its run's thread copies: a
/// retry is this resume, and three reads of the record more (the queue's,
/// the resuming node's, and the one after it settled).
#[test]
fn a_resume_costs_its_budget_before_it_copies() {
    let (_server, node) = super::anywhere::boot_costed();
    indices(&node);
    let held = r#"{"source":"src","target":"dst","wait_for_signal":"go"}"#;
    let r = call(&node, "POST", "/_serverless/migrations/m", Some(held));
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&node, "m", "catching_up");
    let c = call(&node, "POST", "/_serverless/migrations/m/_cancel", None);
    assert_eq!(c.status, 200, "{}", c.text());
    wait_for(&node, "m", "cancelled");
    // Asked again while the cancelled run's thread still holds its indices.
    let started = Instant::now();
    let (status, counts) = loop {
        let (status, counts) =
            super::anywhere::cost(&node, "POST", "/_serverless/migrations/m/_resume");
        if status != 409 || started.elapsed() > Duration::from_secs(10) {
            break (status, counts);
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status, 200);
    let detail = "a resume of a cancelled run on the node that writes its source";
    let of = super::anywhere::of;
    oss_testkit::budget::check(
        "migration.resume.gets",
        of(&counts, &["get", "get_range", "head"]),
        detail,
    );
    oss_testkit::budget::check(
        "migration.resume.puts",
        of(&counts, &["put", "copy"]),
        detail,
    );
    oss_testkit::budget::check("migration.resume.lists", of(&counts, &["list"]), detail);
    wait_for(&node, "m", "catching_up");
    let c = call(&node, "POST", "/_serverless/migrations/m/_cancel", None);
    assert_eq!(c.status, 200, "{}", c.text());
    wait_for(&node, "m", "cancelled");
}
