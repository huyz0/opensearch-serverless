//! docs/specs/index-migration AC-15 through a booted node's routes, at the
//! queued start's start: the signals sent while it waited are kept, a
//! record an older build rewrote without its mark still starts, a target
//! written while it waited fails it with why.

use std::time::Duration;

use oss_blob::FsStore;
use oss_node::writer::migrate::record;
use oss_testkit::TempDir;

use super::queue::{get, one_held, start};
use super::{boot, call, wait_for};

#[test]
fn a_signal_sent_while_queued_is_kept_and_an_unmarked_record_still_starts() {
    let dir = TempDir::new("migration-queue-signal");
    let node = boot(dir.path());
    one_held(&node);
    let body = r#"{"source":"src2","target":"dst2","wait_for_signal":"go2"}"#;
    assert_eq!(start(&node, "two", body)["queued"], true);
    let s = call(
        &node,
        "POST",
        "/_serverless/migrations/two/_signal/go2",
        None,
    );
    assert_eq!(s.status, 200, "{}", s.text());
    // An older build rewriting the record drops the mark.
    let store = FsStore::new(dir.path()).expect("opens");
    let (mut was, at) = record::read(&store, "", "two")
        .expect("reads")
        .expect("queued");
    assert_eq!(was.signals, ["go2"]);
    was.queued = false;
    assert!(
        record::swap(&store, "", at, &was)
            .expect("writes")
            .is_some()
    );
    let go = call(
        &node,
        "POST",
        "/_serverless/migrations/one/_signal/go",
        None,
    );
    assert_eq!(go.status, 200, "{}", go.text());
    // Its own signal arrived while it waited: it cuts over without another.
    let done = wait_for(&node, "two", "cut_over");
    assert_eq!(done["signals"], serde_json::json!(["go2"]), "{done}");
}

#[test]
fn a_target_written_while_queued_fails_the_start_with_why() {
    let dir = TempDir::new("migration-queue-target");
    let node = boot(dir.path());
    one_held(&node);
    let body = r#"{"source":"src2","target":"dst2"}"#;
    assert_eq!(start(&node, "two", body)["queued"], true);
    let w = call(
        &node,
        "PUT",
        "/dst2/_doc/x?refresh=true",
        Some(r#"{"tenant":"z"}"#),
    );
    assert_eq!(w.status, 201, "{}", w.text());
    let c = call(&node, "POST", "/_serverless/migrations/one/_cancel", None);
    assert_eq!(c.status, 200, "{}", c.text());
    let started = std::time::Instant::now();
    let ended = loop {
        let r = get(&node, "two");
        if r["phase"] != "copying" || started.elapsed() > Duration::from_secs(30) {
            break r;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(ended["phase"], "failed", "{ended}");
    let reason = ended["reason"].as_str().unwrap_or_default();
    assert!(reason.contains("not empty"), "{ended}");
    assert!(ended.get("seal_generation").is_none(), "{ended}");
}

/// Whether shard 0 of `name` ranks `node` first of n1 and n2.
fn on(name: &str, node: &str) -> bool {
    oss_cluster::placement::owner(oss_cluster::placement::ShardKey::new(name, 0), ["n1", "n2"])
        == Some(node)
}

/// A node as `boot_fast` boots one, that hands a busy shard to a joiner
/// placement names.
fn handing(root: &std::path::Path, id: &str) -> oss_node::boot::Node {
    let root = root.display().to_string();
    let config = oss_node::boot::NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => id,
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                "OSS_JANITOR_EVERY_MS" => "100",
                "OSS_LEASE_TTL_MS" => "3000",
                "OSS_LEASE_REFRESH_MS" => "1000",
                "OSS_HAND_BACK" => "true",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    oss_node::boot::start(&config).expect("starts")
}

/// The node the head of shard 0 of `index` under `root` names as owner.
fn head_owner(root: &std::path::Path, index: &str) -> Option<String> {
    use std::sync::Arc;

    use oss_blob::{BlobState, FsStore, StateStore};
    let state = BlobState::new(Arc::new(FsStore::new(root).expect("store")));
    let mut buf = vec![0u8; 1 << 16];
    let read = state
        .read(&oss_cluster::heads::shard_head_key("", index, 0), &mut buf)
        .expect("reads")?;
    oss_format::ShardHead::parse(&buf[..read.len])
        .expect("parses")
        .owner_node_id
}

#[test]
fn a_queued_start_whose_source_writer_moved_is_handed_over_and_runs_there() {
    use super::queue::{ONE_SLOT, create, settings};
    let dir = TempDir::new("migration-queue-hand-over");
    let n1 = handing(dir.path(), "n1");
    let one = r#"{"settings":{"number_of_shards":1},"mappings":{"properties":{"tenant":{"type":"keyword"}}}}"#;
    let names = ["m0", "m1", "m2", "m3", "m4", "m5", "m6", "m7", "m8", "m9"];
    let moving = names.iter().copied().find(|n| on(n, "n2")).expect("n2's");
    let mut kept = names.iter().copied().filter(|n| on(n, "n1"));
    let (staying, held_target) = (kept.next().expect("n1's"), kept.next().expect("n1's"));
    for index in [moving, staying, held_target, "t"] {
        create(&n1, index, one);
    }
    let doc =
        format!("{{\"index\":{{\"_index\":\"{moving}\",\"_id\":\"a\"}}}}\n{{\"tenant\":\"a\"}}\n");
    let r = call(&n1, "POST", "/_bulk?refresh=true", Some(&doc));
    assert_eq!(r.status, 200, "{}", r.text());
    settings(&n1, ONE_SLOT);

    let held =
        format!(r#"{{"source":"{staying}","target":"{held_target}","wait_for_signal":"go"}}"#);
    start(&n1, "held", &held);
    wait_for(&n1, "held", "catching_up");
    let queued = start(
        &n1,
        "q",
        &format!(r#"{{"source":"{moving}","target":"t"}}"#),
    );
    assert_eq!(queued["queued"], true, "{queued}");
    let started = get(&n1, "q")["started_millis"].clone();
    // n2 joins and, once n1 sees its lease, writes the moving source.
    let n2 = handing(dir.path(), "n2");
    let since = std::time::Instant::now();
    loop {
        let nodes = call(&n1, "GET", "/_cat/nodes", None);
        if nodes.text().contains("n2") {
            break;
        }
        assert!(
            since.elapsed() < Duration::from_secs(30),
            "{}",
            nodes.text()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    // n1 hands the moving source, being written, to n2 once n2 settled:
    // written until its head names n2, however long a loaded run takes.
    let since = std::time::Instant::now();
    let mut n = 0u32;
    while head_owner(dir.path(), moving).as_deref() != Some("n2") {
        assert!(
            since.elapsed() < Duration::from_secs(90),
            "never handed to n2"
        );
        let doc = format!(r#"{{"tenant":"w{n}"}}"#);
        let w = call(&n1, "PUT", &format!("/{moving}/_doc/w{n}"), Some(&doc));
        assert!(matches!(w.status, 200 | 201), "{}", w.text());
        n = n.saturating_add(1);
        std::thread::sleep(Duration::from_millis(150));
    }
    // The slot frees: the queued start's source is n2's now.
    let go = call(&n1, "POST", "/_serverless/migrations/held/_signal/go", None);
    assert!(matches!(go.status, 200 | 409), "{}", go.text());
    let since = std::time::Instant::now();
    let done = loop {
        let r = get(&n2, "q");
        if matches!(
            r["phase"].as_str(),
            Some("cut_over" | "failed" | "cancelled")
        ) || since.elapsed() > Duration::from_secs(60)
        {
            break r;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(done["phase"], "cut_over", "{done}");
    assert_eq!(done["node"], "n2", "ran on the writer it moved to: {done}");
    assert_eq!(
        done["started_millis"], started,
        "the queued start's own record"
    );
}

/// Frees `node`'s one slot by cancelling held run `one`, and waits until
/// queued run `two` leaves `copying`.
fn free_slot_and_wait(node: &oss_node::boot::Node) -> serde_json::Value {
    let c = call(node, "POST", "/_serverless/migrations/one/_cancel", None);
    assert_eq!(c.status, 200, "{}", c.text());
    let started = std::time::Instant::now();
    loop {
        let r = get(node, "two");
        if r["phase"] != "copying" || started.elapsed() > Duration::from_secs(30) {
            break r;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_source_deleted_while_queued_fails_the_start_with_why() {
    let dir = TempDir::new("migration-queue-source-gone");
    let node = boot(dir.path());
    one_held(&node);
    let body = r#"{"source":"src2","target":"dst2"}"#;
    assert_eq!(start(&node, "two", body)["queued"], true);
    let d = call(&node, "DELETE", "/src2", None);
    assert_eq!(d.status, 200, "{}", d.text());
    let r = call(&node, "PUT", "/src2", Some(super::MAPPING));
    assert_eq!(r.status, 200, "{}", r.text());
    let ended = free_slot_and_wait(&node);
    assert_eq!(ended["phase"], "failed", "{ended}");
    let reason = ended["reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("was deleted while the run was queued"),
        "{ended}"
    );
}

#[test]
fn a_cancel_whose_nudge_was_lost_ends_the_queued_start_when_its_slot_frees() {
    let dir = TempDir::new("migration-queue-cancel-lost");
    let node = boot(dir.path());
    one_held(&node);
    assert_eq!(
        start(&node, "two", r#"{"source":"src2","target":"dst2"}"#)["queued"],
        true
    );
    // A cancel written to the record by a node whose nudge never came.
    let store = FsStore::new(dir.path()).expect("opens");
    let (mut was, at) = record::read(&store, "", "two")
        .expect("reads")
        .expect("queued");
    was.cancel_requested = true;
    assert!(
        record::swap(&store, "", at, &was)
            .expect("writes")
            .is_some()
    );
    let ended = free_slot_and_wait(&node);
    assert_eq!(ended["phase"], "cancelled", "{ended}");
    assert_eq!(ended["reason"], "cancelled while queued", "{ended}");
}
