//! docs/specs/index-migration AC-6 through a booted node's routes: the
//! target's seal ends a replaced run and is closed at a cutover.

use std::time::Duration;

use oss_testkit::TempDir;

use super::{MAPPING, alias_members, boot, call, count, indices, json, wait_for};
use oss_node::boot::Node;

/// The uuid of index `name`.
fn uuid_of(node: &Node, name: &str) -> String {
    let r = call(node, "GET", &format!("/{name}/_settings"), None);
    assert_eq!(r.status, 200, "{}", r.text());
    json(&r)[name]["settings"]["index"]["uuid"]
        .as_str()
        .expect("uuid")
        .to_owned()
}

/// AC-6: a run another run into its target replaced writes nothing more
/// into it and never cuts over; a run that cut over sealed itself.
#[test]
fn a_replaced_run_writes_no_more_into_its_target_and_never_cuts_over() {
    use oss_blob::FsStore;
    use oss_node::writer::migrate::seal;
    let dir = TempDir::new("migration-seal");
    let node = boot(dir.path());
    indices(&node);
    let body = r#"{"source":"src","target":"dst","wait_for_signal":"go"}"#;
    let r = call(&node, "POST", "/_serverless/migrations/first", Some(body));
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&node, "first", "catching_up");
    let store = FsStore::new(dir.path()).expect("opens");
    let target = uuid_of(&node, "dst");
    let (open, _) = seal::read(&store, "", &target)
        .expect("reads")
        .expect("the start wrote the seal");
    assert_eq!((open.epoch, open.sealed), (1, 0));
    // Another run into `dst` starts elsewhere, as a takeover would.
    assert_eq!(seal::begin(&store, "", &target), Ok(2));
    let w = call(
        &node,
        "PUT",
        "/src/_doc/late?refresh=true",
        Some(r#"{"tenant":"a"}"#),
    );
    assert_eq!(w.status, 201, "{}", w.text());
    // The run may read the late write in a tail round, and so be ended by
    // the seal, before the signal arrives.
    let s = call(
        &node,
        "POST",
        "/_serverless/migrations/first/_signal/go",
        None,
    );
    assert!(
        s.status == 200 || (s.status == 409 && s.text().contains("already ended: failed")),
        "{}",
        s.text()
    );
    let record = loop {
        let r = call(&node, "GET", "/_serverless/migrations/first", None);
        let record = json(&r);
        if record["phase"] == "failed" || record["phase"] == "cut_over" {
            break record;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(record["phase"], "failed", "{record}");
    let reason = record["reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("(400): [migration_sealed_exception]"),
        "refused, neither retried nor counted superseded: {record}"
    );
    assert_eq!(alias_members(&node), ["src"], "no cutover");
    let r = call(&node, "POST", "/dst/_refresh", None);
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(count(&node, "dst", "{}"), 30, "the late write never landed");

    let r = call(&node, "PUT", "/dst2", Some(MAPPING));
    assert_eq!(r.status, 200, "{}", r.text());
    let body = r#"{"source":"src","target":"dst2"}"#;
    let r = call(&node, "POST", "/_serverless/migrations/second", Some(body));
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&node, "second", "cut_over");
    let (closed, _) = seal::read(&store, "", &uuid_of(&node, "dst2"))
        .expect("reads")
        .expect("written");
    assert_eq!(
        (closed.epoch, closed.sealed),
        (1, 1),
        "sealed at its cutover"
    );
}
