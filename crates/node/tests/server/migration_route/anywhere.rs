//! A cancel or a signal is written into the migration record, so a record
//! changed by another writer while the run waits does not leave the run's
//! last write stuck, a cancel written by another node is taken by the run
//! when it next reads its record, a record whose run ended in this process
//! is cancelled at once and one naming another process is not, a run whose
//! record names another run writes nothing more, a resume waits for a
//! signal of its own, and an ask costs one read and one write.

use std::sync::Arc;

use oss_blob::emulator::http::S3Server;
use oss_blob::s3::sigv4::Credentials;
use oss_blob::{Emulator, FsStore};
use oss_node::boot::{Node, NodeConfig, start};
use oss_node::writer::migrate::record;
use oss_testkit::TempDir;

use super::{alias_members, boot, call, indices, wait_for};

/// The record of migration `id` as the store holds it.
fn stored(dir: &TempDir, id: &str) -> (record::Record, u64) {
    let store = FsStore::new(dir.path()).expect("opens");
    record::read(&store, "", id)
        .expect("reads")
        .expect("a record")
}

/// Writes `record` over generation `at`, as another node would.
fn write(dir: &TempDir, at: u64, record: &record::Record) {
    let store = FsStore::new(dir.path()).expect("opens");
    assert!(
        record::swap(&store, "", at, record)
            .expect("writes")
            .is_some()
    );
}

const HELD: &str = r#"{"source":"src","target":"dst","wait_for_signal":"go"}"#;

#[test]
fn a_record_another_writer_moved_still_takes_the_runs_cancel() {
    let dir = TempDir::new("migration-moved-record");
    let node = boot(dir.path());
    indices(&node);
    let r = call(&node, "POST", "/_serverless/migrations/m", Some(HELD));
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&node, "m", "catching_up");
    // Another writer moves the record under the run.
    let store = FsStore::new(dir.path()).expect("opens");
    let (mut moved, at) = record::read(&store, "", "m")
        .expect("reads")
        .expect("a record");
    moved.signals.push("unrelated".to_owned());
    assert!(
        record::swap(&store, "", at, &moved)
            .expect("writes")
            .is_some()
    );

    let c = call(&node, "POST", "/_serverless/migrations/m/_cancel", None);
    assert_eq!(c.status, 200, "{}", c.text());
    let ended = wait_for(&node, "m", "cancelled");
    assert_eq!(ended["signals"][0], "unrelated", "kept: {ended}");
    assert_eq!(alias_members(&node), ["src"]);
}

#[test]
fn a_cancel_written_elsewhere_is_taken_at_the_runs_next_read() {
    let dir = TempDir::new("migration-cancel-elsewhere");
    let node = boot(dir.path());
    indices(&node);
    let r = call(&node, "POST", "/_serverless/migrations/m", Some(HELD));
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&node, "m", "catching_up");
    // Another node wrote the cancel; its nudge never arrived.
    let store = FsStore::new(dir.path()).expect("opens");
    let (mut asked, at) = record::read(&store, "", "m")
        .expect("reads")
        .expect("a record");
    asked.cancel_requested = true;
    assert!(
        record::swap(&store, "", at, &asked)
            .expect("writes")
            .is_some()
    );

    // The signal makes the run read its record before it fences: it finds
    // the cancel first.
    let s = call(&node, "POST", "/_serverless/migrations/m/_signal/go", None);
    assert_eq!(s.status, 200, "{}", s.text());
    let ended = wait_for(&node, "m", "cancelled");
    assert_eq!(ended["cancel_requested"], true, "{ended}");
    assert_eq!(alias_members(&node), ["src"], "no cutover");
}

#[test]
fn a_cancel_of_a_record_no_live_run_holds_ends_it_at_once() {
    let dir = TempDir::new("migration-cancel-orphan");
    let node = boot(dir.path());
    indices(&node);
    let r = call(&node, "POST", "/_serverless/migrations/m", Some(HELD));
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&node, "m", "catching_up");
    // A record that names this process, which runs no such migration: its
    // thread ended before it could write the end.
    let store = FsStore::new(dir.path()).expect("opens");
    let (mut orphan, _) = record::read(&store, "", "m")
        .expect("reads")
        .expect("a record");
    "orphan".clone_into(&mut orphan.id);
    assert!(
        record::create(&store, "", &orphan)
            .expect("writes")
            .is_some()
    );

    let c = call(
        &node,
        "POST",
        "/_serverless/migrations/orphan/_cancel",
        None,
    );
    assert_eq!(c.status, 200, "{}", c.text());
    let r = call(&node, "GET", "/_serverless/migrations/orphan", None);
    assert!(r.text().contains(r#""phase":"cancelled""#), "{}", r.text());
    // The other run, live here, is untouched by it, and a second cancel of
    // the ended record is refused.
    let r = call(&node, "GET", "/_serverless/migrations/m", None);
    assert!(
        r.text().contains(r#""phase":"catching_up""#),
        "{}",
        r.text()
    );
    let again = call(
        &node,
        "POST",
        "/_serverless/migrations/orphan/_cancel",
        None,
    );
    assert_eq!(again.status, 409, "{}", again.text());
    let c = call(&node, "POST", "/_serverless/migrations/m/_cancel", None);
    assert_eq!(c.status, 200, "{}", c.text());
    wait_for(&node, "m", "cancelled");
}

#[test]
fn a_cancel_of_a_record_naming_another_process_waits_for_its_run() {
    let dir = TempDir::new("migration-cancel-other");
    let node = boot(dir.path());
    indices(&node);
    let r = call(&node, "POST", "/_serverless/migrations/m", Some(HELD));
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&node, "m", "catching_up");
    let (mut other, _) = stored(&dir, "m");
    "elsewhere".clone_into(&mut other.id);
    other.node = Some("n2".to_owned());
    other.ephemeral = Some("its-process".to_owned());
    let store = FsStore::new(dir.path()).expect("opens");
    assert!(
        record::create(&store, "", &other)
            .expect("writes")
            .is_some()
    );
    // This node's view of the members may be stale: the record is not
    // ended on it, only asked.
    let c = call(
        &node,
        "POST",
        "/_serverless/migrations/elsewhere/_cancel",
        None,
    );
    assert_eq!(c.status, 200, "{}", c.text());
    let (asked, at) = stored(&dir, "elsewhere");
    assert_eq!(asked.phase.name(), "catching_up");
    assert!(asked.cancel_requested);
    // Asked again: nothing more is written.
    let c = call(
        &node,
        "POST",
        "/_serverless/migrations/elsewhere/_cancel",
        None,
    );
    assert_eq!(c.status, 200, "{}", c.text());
    assert_eq!(stored(&dir, "elsewhere").1, at, "the same record");
    let c = call(&node, "POST", "/_serverless/migrations/m/_cancel", None);
    assert_eq!(c.status, 200, "{}", c.text());
    wait_for(&node, "m", "cancelled");
}

#[test]
fn a_run_whose_record_names_another_run_writes_nothing_more() {
    let dir = TempDir::new("migration-taken");
    let node = boot(dir.path());
    indices(&node);
    let r = call(&node, "POST", "/_serverless/migrations/m", Some(HELD));
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&node, "m", "catching_up");
    // Another process took the record, as an adoption would.
    let (mut took, at) = stored(&dir, "m");
    took.node = Some("n2".to_owned());
    took.ephemeral = Some("the-taker".to_owned());
    write(&dir, at, &took);
    // The signal reaches the run here, which reads its record before its
    // fence and stops.
    let s = call(&node, "POST", "/_serverless/migrations/m/_signal/go", None);
    assert_eq!(s.status, 200, "{}", s.text());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let r = call(&node, "POST", "/_serverless/migrations/m/_resume", None);
        assert_eq!(r.status, 409, "never resumed here: {}", r.text());
        if !r.text().contains("runs on this node") {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "the run never left");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let (after, _) = stored(&dir, "m");
    assert_eq!(after.node.as_deref(), Some("n2"));
    assert_eq!(after.phase.name(), "catching_up", "no end written");
    assert_eq!(after.signals, ["go"]);
    assert_eq!(alias_members(&node), ["src"], "no cutover");
}

#[test]
fn a_resumed_run_waits_for_a_signal_of_its_own() {
    let dir = TempDir::new("migration-resume-signal");
    let node = boot(dir.path());
    indices(&node);
    let r = call(&node, "POST", "/_serverless/migrations/m", Some(HELD));
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&node, "m", "catching_up");
    let c = call(&node, "POST", "/_serverless/migrations/m/_cancel", None);
    assert_eq!(c.status, 200, "{}", c.text());
    wait_for(&node, "m", "cancelled");
    // The last run had its signal.
    let (mut signalled, at) = stored(&dir, "m");
    signalled.signals.push("go".to_owned());
    write(&dir, at, &signalled);

    // The cancelled run frees its indices just after it records its end.
    let r = super::resume_when_free(&node, "m");
    assert_eq!(r.status, 200, "{}", r.text());
    let resumed = wait_for(&node, "m", "catching_up");
    assert!(resumed.get("signals").is_none(), "{resumed}");
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(
        alias_members(&node),
        ["src"],
        "no cutover on the old signal"
    );
    let s = call(&node, "POST", "/_serverless/migrations/m/_signal/go", None);
    assert_eq!(s.status, 200, "{}", s.text());
    wait_for(&node, "m", "cut_over");
}

/// A node over an emulated S3 front end, so a conditional write costs one
/// request as on S3 (the fs store reads a generation to make one), that
/// reports a request's store cost when asked.
pub(super) fn boot_costed() -> (S3Server, Node) {
    let server = S3Server::start(
        Arc::new(Emulator::new(1 << 28, 11)),
        "askcost",
        "us-east-1",
        Credentials::new("askaccess", "asksecret"),
    )
    .expect("the S3 front end");
    let endpoint = server.endpoint();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "s3",
                "OSS_S3_ENDPOINT" => endpoint.as_str(),
                "OSS_S3_BUCKET" => "askcost",
                "OSS_S3_REGION" => "us-east-1",
                "OSS_S3_ACCESS_KEY" => "askaccess",
                "OSS_S3_SECRET_KEY" => "asksecret",
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                "OSS_STORE_USAGE" => "true",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    let node = start(&config).expect("starts");
    (server, node)
}

/// The store requests of `method target`, from the cost header.
pub(super) fn cost(node: &Node, method: &str, target: &str) -> (u16, Vec<(String, u64)>) {
    let (status, counts, _) = cost_and_body(node, method, target);
    (status, counts)
}

/// As [`cost`], with the response's body.
pub(super) fn cost_and_body(
    node: &Node,
    method: &str,
    target: &str,
) -> (u16, Vec<(String, u64)>, String) {
    cost_of_body(node, method, target, "")
}

/// As [`cost_and_body`], sending `body` as JSON.
pub(super) fn cost_of_body(
    node: &Node,
    method: &str,
    target: &str,
    body: &str,
) -> (u16, Vec<(String, u64)>, String) {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(node.addr()).expect("connects");
    let head = format!(
        "{method} {target} HTTP/1.1\r\nhost: test\r\nconnection: close\r\n\
         x-opensearch-serverless-cost: report\r\ncontent-type: application/json\r\n\
         content-length: {}\r\n\r\n{body}",
        body.len()
    );
    s.write_all(head.as_bytes()).expect("sends");
    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
        }
    }
    let text = String::from_utf8_lossy(&raw).into_owned();
    let status = text[9..12].parse().expect("a status");
    let value = text
        .lines()
        .find_map(|l| l.strip_prefix("x-opensearch-serverless-cost: "))
        .unwrap_or_else(|| panic!("a cost header: {text}"));
    let counts = value
        .split(';')
        .filter_map(|kv| kv.split_once('='))
        .filter_map(|(k, v)| Some((k.to_owned(), v.parse().ok()?)))
        .collect();
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_owned())
        .unwrap_or_default();
    (status, counts, body)
}

pub(super) fn of(counts: &[(String, u64)], kinds: &[&str]) -> u64 {
    counts
        .iter()
        .filter(|(k, _)| kinds.contains(&k.as_str()))
        .map(|(_, n)| n)
        .sum()
}

#[test]
fn a_cancel_and_a_signal_cost_one_read_and_one_write() {
    let (server, node) = boot_costed();
    indices(&node);
    let r = call(&node, "POST", "/_serverless/migrations/m", Some(HELD));
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&node, "m", "catching_up");
    // A record naming another process: nothing is sent to it, as no
    // transport reaches it, so the counts are the ask's alone.
    let store = server.store();
    let (mut other, _) = record::read(store, "", "m")
        .expect("reads")
        .expect("a record");
    "elsewhere".clone_into(&mut other.id);
    other.node = Some("n2".to_owned());
    other.ephemeral = Some("its-process".to_owned());
    assert!(record::create(store, "", &other).expect("writes").is_some());
    let detail = "a cancel or a signal of a migration whose run is on another node";
    let (status, signal) = cost(
        &node,
        "POST",
        "/_serverless/migrations/elsewhere/_signal/go",
    );
    assert_eq!(status, 200);
    oss_testkit::budget::check(
        "migration.ask.gets",
        of(&signal, &["get", "get_range", "head"]),
        detail,
    );
    oss_testkit::budget::check("migration.ask.puts", of(&signal, &["put", "copy"]), detail);
    oss_testkit::budget::check("migration.ask.lists", of(&signal, &["list"]), detail);
    let (status, cancel) = cost(&node, "POST", "/_serverless/migrations/elsewhere/_cancel");
    assert_eq!(status, 200);
    oss_testkit::budget::check(
        "migration.ask.gets",
        of(&cancel, &["get", "get_range", "head"]),
        detail,
    );
    oss_testkit::budget::check("migration.ask.puts", of(&cancel, &["put", "copy"]), detail);
    oss_testkit::budget::check("migration.ask.lists", of(&cancel, &["list"]), detail);
    let c = call(&node, "POST", "/_serverless/migrations/m/_cancel", None);
    assert_eq!(c.status, 200, "{}", c.text());
    wait_for(&node, "m", "cancelled");
}
