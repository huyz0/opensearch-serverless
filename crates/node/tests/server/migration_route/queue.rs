//! docs/specs/index-migration AC-15 through a booted node's routes: a start
//! past `serverless.migration.max_running` waits in its node's queue, with
//! no seal moved, and starts once a slot frees; a cancel ends a queued
//! start at once; the queue's bounds refuse with a 429; a queued start
//! whose node is gone waits again on its source's writer.

use std::time::Duration;

use oss_blob::FsStore;
use oss_node::boot::Node;
use oss_node::writer::migrate::{record, seal};
use oss_testkit::TempDir;

use super::adopt::{boot_fast, seed};
use super::{MAPPING, boot, call, count, indices, json, wait_for};

pub(super) fn settings(node: &Node, body: &str) {
    let r = call(node, "PUT", "/_cluster/settings", Some(body));
    assert_eq!(r.status, 200, "{}", r.text());
}

pub(super) fn create(node: &Node, index: &str, body: &str) {
    let r = call(node, "PUT", &format!("/{index}"), Some(body));
    assert_eq!(r.status, 200, "{index}: {}", r.text());
}

fn uuid_of(node: &Node, name: &str) -> String {
    let r = call(node, "GET", &format!("/{name}/_settings"), None);
    assert_eq!(r.status, 200, "{}", r.text());
    json(&r)[name]["settings"]["index"]["uuid"]
        .as_str()
        .expect("uuid")
        .to_owned()
}

pub(super) fn start(node: &Node, id: &str, body: &str) -> serde_json::Value {
    let r = call(
        node,
        "POST",
        &format!("/_serverless/migrations/{id}"),
        Some(body),
    );
    assert_eq!(r.status, 200, "{id}: {}", r.text());
    json(&r)
}

pub(super) fn get(node: &Node, id: &str) -> serde_json::Value {
    let r = call(node, "GET", &format!("/_serverless/migrations/{id}"), None);
    assert_eq!(r.status, 200, "{}", r.text());
    json(&r)
}

pub(super) const ONE_SLOT: &str = r#"{"persistent":{"serverless.migration.max_running":1}}"#;
const HELD: &str = r#"{"source":"src","target":"dst","wait_for_signal":"go"}"#;

/// `src` and `dst` as [`indices`] makes them, a held run `one` of them in
/// the node's one slot, and `src2` with two documents, `dst2` empty.
pub(super) fn one_held(node: &Node) {
    indices(node);
    settings(node, ONE_SLOT);
    for index in ["src2", "dst2"] {
        create(node, index, MAPPING);
    }
    let r = call(
        node,
        "POST",
        "/_bulk?refresh=true",
        Some(
            "{\"index\":{\"_index\":\"src2\",\"_id\":\"a\"}}\n{\"tenant\":\"a\"}\n\
             {\"index\":{\"_index\":\"src2\",\"_id\":\"b\"}}\n{\"tenant\":\"b\"}\n",
        ),
    );
    assert_eq!(json(&r)["errors"], false, "{}", r.text());
    assert_eq!(start(node, "one", HELD)["queued"], serde_json::Value::Null);
    wait_for(node, "one", "catching_up");
}

#[test]
fn a_start_past_the_limit_waits_unsealed_and_starts_when_a_slot_frees() {
    let dir = TempDir::new("migration-queue");
    let node = boot(dir.path());
    one_held(&node);
    let r = start(&node, "two", r#"{"source":"src2","target":"dst2"}"#);
    assert_eq!(r["queued"], true, "{r}");
    let queued = get(&node, "two");
    assert_eq!(queued["phase"], "copying", "{queued}");
    assert_eq!(queued["queued"], true, "{queued}");
    assert!(queued.get("seal_generation").is_none(), "{queued}");
    let store = FsStore::new(dir.path()).expect("opens");
    let target = uuid_of(&node, "dst2");
    assert_eq!(seal::read(&store, "", &target), Ok(None), "no seal moved");
    // The queued run waits behind the held one.
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(get(&node, "two")["queued"], true);
    let go = call(
        &node,
        "POST",
        "/_serverless/migrations/one/_signal/go",
        None,
    );
    assert_eq!(go.status, 200, "{}", go.text());
    wait_for(&node, "one", "cut_over");
    let done = wait_for(&node, "two", "cut_over");
    assert!(done.get("queued").is_none(), "{done}");
    assert_eq!(
        done["started_millis"], queued["started_millis"],
        "the queued start's own record ran"
    );
    let (sealed, _) = seal::read(&store, "", &target)
        .expect("reads")
        .expect("moved at its start");
    assert_eq!(sealed.epoch, 1, "moved once, when the run started");
    assert_eq!(count(&node, "dst2", "{}"), 2);
}

#[test]
fn a_cancel_ends_a_queued_start_at_once_and_frees_its_indices() {
    let dir = TempDir::new("migration-queue-cancel");
    let node = boot(dir.path());
    one_held(&node);
    let body = r#"{"source":"src2","target":"dst2"}"#;
    assert_eq!(start(&node, "two", body)["queued"], true);
    // A queued start is resumed by nobody but its slot.
    let r = call(&node, "POST", "/_serverless/migrations/two/_resume", None);
    assert_eq!(r.status, 409, "{}", r.text());
    assert!(r.text().contains("is queued"), "{}", r.text());
    // Its indices are taken while it waits.
    let r = call(
        &node,
        "POST",
        "/_serverless/migrations/three",
        Some(r#"{"source":"dst2","target":"src2"}"#),
    );
    assert_eq!(r.status, 409, "{}", r.text());
    let c = call(&node, "POST", "/_serverless/migrations/two/_cancel", None);
    assert_eq!(c.status, 200, "{}", c.text());
    let ended = get(&node, "two");
    assert_eq!(ended["phase"], "cancelled", "{ended}");
    assert!(ended.get("queued").is_none(), "{ended}");
    // Freed at once: a new start of the same indices waits in its place.
    assert_eq!(start(&node, "three", body)["queued"], true);
    let c = call(&node, "POST", "/_serverless/migrations/one/_cancel", None);
    assert_eq!(c.status, 200, "{}", c.text());
    wait_for(&node, "three", "cut_over");
    assert_eq!(get(&node, "two")["phase"], "cancelled", "never started");
}

#[test]
fn the_queues_bounds_refuse_with_a_429_and_fairness_is_by_bucket_group() {
    let dir = TempDir::new("migration-queue-bounds");
    let node = boot(dir.path());
    one_held(&node);
    let grouped = r#"{"settings":{"number_of_shards":1,"index.serverless.bucket_group":"acme"},"mappings":{"properties":{"tenant":{"type":"keyword"}}}}"#;
    for index in ["g1", "g2", "t1", "t2", "t3"] {
        create(
            &node,
            index,
            if index.starts_with('g') {
                grouped
            } else {
                MAPPING
            },
        );
    }
    // Shards of g1 and g2 open here, so their group is known.
    for index in ["g1", "g2"] {
        let r = call(
            &node,
            "PUT",
            &format!("/{index}/_doc/x?refresh=true"),
            Some("{}"),
        );
        assert_eq!(r.status, 201, "{}", r.text());
    }
    settings(
        &node,
        r#"{"persistent":{"serverless.migration.max_queued":2,"serverless.migration.max_queued_per_tenant":1}}"#,
    );
    assert_eq!(
        start(&node, "q1", r#"{"source":"g1","target":"t1"}"#)["queued"],
        true
    );
    let r = call(
        &node,
        "POST",
        "/_serverless/migrations/q2",
        Some(r#"{"source":"g2","target":"t2"}"#),
    );
    assert_eq!(r.status, 429, "one of tenant acme waits: {}", r.text());
    assert!(r.text().contains("tenant [acme]"), "{}", r.text());
    assert_eq!(
        call(&node, "GET", "/_serverless/migrations/q2", None).status,
        404
    );
    assert_eq!(
        start(&node, "q3", r#"{"source":"src2","target":"t3"}"#)["queued"],
        true
    );
    let r = call(
        &node,
        "POST",
        "/_serverless/migrations/q4",
        Some(r#"{"source":"dst2","target":"t2"}"#),
    );
    assert_eq!(r.status, 429, "two wait: {}", r.text());
    assert!(r.text().contains("max_queued"), "{}", r.text());
}

/// What a start that queues costs on its node: the existence read, the
/// cluster settings, the registry and the record; no seal.
#[test]
fn a_queued_start_costs_its_budget() {
    let (_server, node) = super::anywhere::boot_costed();
    one_held(&node);
    let (status, counts, body) = super::anywhere::cost_of_body(
        &node,
        "POST",
        "/_serverless/migrations/two",
        r#"{"source":"src2","target":"dst2"}"#,
    );
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"queued\":true"), "{body}");
    let detail = "a start past the running limit, queued on the node that writes its source";
    let of = super::anywhere::of;
    oss_testkit::budget::check(
        "migration.queue.gets",
        of(&counts, &["get", "get_range", "head"]),
        detail,
    );
    oss_testkit::budget::check(
        "migration.queue.puts",
        of(&counts, &["put", "copy"]),
        detail,
    );
    oss_testkit::budget::check("migration.queue.lists", of(&counts, &["list"]), detail);
    let c = call(&node, "POST", "/_serverless/migrations/one/_cancel", None);
    assert_eq!(c.status, 200, "{}", c.text());
    wait_for(&node, "two", "cut_over");
}

#[test]
fn a_queued_start_whose_node_is_gone_waits_again_on_its_source_writer() {
    let dir = TempDir::new("migration-queue-gone");
    let n1 = boot_fast(dir.path(), "n1");
    let one = r#"{"settings":{"number_of_shards":1},"mappings":{"properties":{"tenant":{"type":"keyword"}}}}"#;
    for index in ["one", "dst1"] {
        create(&n1, index, one);
    }
    let r = call(
        &n1,
        "POST",
        "/_bulk?refresh=true",
        Some("{\"index\":{\"_index\":\"one\",\"_id\":\"a\"}}\n{\"tenant\":\"a\"}\n"),
    );
    assert_eq!(json(&r)["errors"], false, "{}", r.text());
    // A start n2 queued, n2's process now gone; n2 owns its bucket.
    let id = super::retry::owned_by(&["q0", "q1", "q2", "q3", "q4", "q5", "q6", "q7"], "n2");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after the epoch");
    let started = u64::try_from(now.as_millis())
        .expect("fits")
        .saturating_sub(3_600_000);
    let queued = record::Record {
        id: id.to_owned(),
        source: "one".to_owned(),
        source_uuid: uuid_of(&n1, "one"),
        target: "dst1".to_owned(),
        query: None,
        wait_for_signal: None,
        phase: record::Phase::Copying,
        reason: None,
        copied: 0,
        tail: 0,
        started_millis: started,
        node: Some("n2".to_owned()),
        ephemeral: Some("gone".to_owned()),
        seal: None,
        cancel_requested: false,
        signals: Vec::new(),
        attempts: 0,
        retry_at_millis: None,
        queued: true,
    };
    let store = FsStore::new(dir.path()).expect("opens");
    seed(&store, &queued, ("n2", "gone"));
    let _n2 = boot_fast(dir.path(), "n2");
    let done = super::retry::wait_until(&n1, id, |r| {
        matches!(
            r["phase"].as_str(),
            Some("cut_over" | "failed" | "cancelled")
        )
    });
    assert_eq!(done["phase"], "cut_over", "never written failed: {done}");
    assert_eq!(done["node"], "n1", "{done}");
    assert_eq!(done["started_millis"], started, "{done}");
}

#[test]
fn a_cancel_on_another_node_ends_a_queued_start_and_frees_it_on_its_node() {
    let dir = TempDir::new("migration-queue-cancel-remote");
    let n1 = boot_fast(dir.path(), "n1");
    let one = r#"{"settings":{"number_of_shards":1},"mappings":{"properties":{"tenant":{"type":"keyword"}}}}"#;
    for index in ["a", "a2", "b", "b2"] {
        create(&n1, index, one);
    }
    settings(&n1, ONE_SLOT);
    start(
        &n1,
        "held",
        r#"{"source":"a","target":"a2","wait_for_signal":"go"}"#,
    );
    wait_for(&n1, "held", "catching_up");
    let body = r#"{"source":"b","target":"b2"}"#;
    assert_eq!(start(&n1, "waits", body)["queued"], true);
    let n2 = boot_fast(dir.path(), "n2");
    let c = call(&n2, "POST", "/_serverless/migrations/waits/_cancel", None);
    assert_eq!(c.status, 200, "{}", c.text());
    assert_eq!(get(&n2, "waits")["phase"], "cancelled", "at once");
    // The nudge dropped it from n1's queue: its indices are free there.
    let started = std::time::Instant::now();
    let r = loop {
        let r = call(&n1, "POST", "/_serverless/migrations/again", Some(body));
        if r.status != 409 || started.elapsed() > Duration::from_secs(10) {
            break r;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(r.status, 200, "{}", r.text());
    let go = call(&n1, "POST", "/_serverless/migrations/held/_signal/go", None);
    assert_eq!(go.status, 200, "{}", go.text());
    wait_for(&n1, "again", "cut_over");
    assert_eq!(get(&n1, "waits")["phase"], "cancelled", "never started");
}
