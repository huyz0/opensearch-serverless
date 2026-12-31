//! docs/specs/index-migration AC-13 through a booted node's routes: runs
//! whose process is gone are taken over by the owner of their bucket once
//! it learns the live members. A run left mid-copy is resumed and cuts
//! over; one a cancel was asked of is cancelled; one that never named its
//! seal is failed; one whose source is gone is failed with why, and so is
//! a failed one waiting to be resumed on its own; an entry a
//! start that lost its record left behind is made the record's again; a
//! final record's entry is marked final; and an entry that named no record
//! past its grace is removed.

use oss_blob::FsStore;
use oss_node::boot::{Node, NodeConfig, start};
use oss_node::writer::migrate::{bucket, record};
use oss_testkit::TempDir;

use super::{call, indices, wait_for};

fn now_millis() -> u64 {
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after the epoch");
    u64::try_from(since.as_millis()).expect("fits")
}

const HELD: &str = r#"{"source":"src","target":"dst","wait_for_signal":"go"}"#;

/// Node `id` over `root`, learning its live members every 100 ms, its
/// lease lapsing after 3 s.
pub(super) fn boot_fast(root: &std::path::Path, id: &str) -> Node {
    let root = root.display().to_string();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => id,
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                "OSS_JANITOR_EVERY_MS" => "100",
                "OSS_LEASE_TTL_MS" => "3000",
                "OSS_LEASE_REFRESH_MS" => "1000",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

/// The registry entry for `id`, as the store holds it.
fn entry(store: &FsStore, id: &str) -> Option<bucket::Entry> {
    let count = bucket::count(store, &bucket::migrations("")).expect("count");
    let b = bucket::bucket_of(id, count);
    let (page, _) = bucket::read_page(store, &bucket::migrations(""), b, 0).expect("reads")?;
    page.entries.into_iter().find(|e| e.id == id)
}

/// Registers `record` in its bucket as run by `runner`, and writes it.
pub(super) fn seed(store: &FsStore, record: &record::Record, runner: (&str, &str)) {
    let count = bucket::count(store, &bucket::migrations("")).expect("count");
    let e = bucket::Entry {
        id: record.id.clone(),
        kind: bucket::Kind::Migration,
        source: record.source.clone(),
        target: record.target.clone(),
        state: bucket::State::Active,
        started_millis: record.started_millis,
        runner: Some((runner.0.to_owned(), runner.1.to_owned())),
    };
    bucket::put(store, &bucket::migrations(""), count, &e).expect("put");
    assert!(record::create(store, "", record).expect("writes").is_some());
}

#[test]
fn runs_whose_process_is_gone_are_taken_over_at_boot() {
    let dir = TempDir::new("migration-adopt");
    let gone = {
        let node = boot_fast(dir.path(), "n1");
        indices(&node);
        let r = call(&node, "POST", "/_serverless/migrations/m", Some(HELD));
        assert_eq!(r.status, 200, "{}", r.text());
        wait_for(&node, "m", "catching_up");
        let store = FsStore::new(dir.path()).expect("opens");
        let (m, _) = record::read(&store, "", "m").expect("reads").expect("m");
        m
        // The process stops here, its run in `catching_up`.
    };
    let process = gone.ephemeral.clone().expect("its process");
    let store = FsStore::new(dir.path()).expect("opens");
    let like = |id: &str| {
        let mut r = gone.clone();
        id.clone_into(&mut r.id);
        r
    };
    let mut cancel = like("c");
    cancel.cancel_requested = true;
    seed(&store, &cancel, ("n1", &process));
    let mut early = like("f");
    early.seal = None;
    seed(&store, &early, ("n1", &process));
    // An entry a start that lost its record left behind: it names another
    // process and start than the record does.
    let mut lost = like("s");
    lost.cancel_requested = true;
    let mut loser = lost.clone();
    loser.started_millis = lost.started_millis + 1;
    loser.ephemeral = Some("the-loser".to_owned());
    seed(&store, &loser, ("n1", "the-loser"));
    assert!(
        record::swap(
            &store,
            "",
            record::read(&store, "", "s").expect("reads").expect("s").1,
            &lost
        )
        .expect("writes")
        .is_some()
    );
    // A run whose source is gone cannot be resumed anywhere.
    let mut deleted = like("d");
    "nosuch".clone_into(&mut deleted.source);
    seed(&store, &deleted, ("n1", &process));
    // A failed run waiting to be resumed on its own, due now, whose node
    // is gone: this node resumes it, and its source is gone too.
    let mut waiting = like("w");
    "nosuch".clone_into(&mut waiting.source);
    waiting.phase = record::Phase::Failed;
    waiting.retry_at_millis = Some(now_millis());
    seed(&store, &waiting, ("n1", &process));
    let mut ended = like("e");
    ended.phase = record::Phase::Cancelled;
    seed(&store, &ended, ("n1", &process));
    // An entry whose start stopped before its record, an hour ago, and one
    // just now, still in its grace.
    let count = bucket::count(&store, &bucket::migrations("")).expect("count");
    for (id, age) in [("x", 3_600_000u64), ("y", 0)] {
        let e = bucket::Entry {
            id: id.to_owned(),
            kind: bucket::Kind::Migration,
            source: "src".to_owned(),
            target: "dst".to_owned(),
            state: bucket::State::Active,
            started_millis: now_millis().saturating_sub(age),
            runner: Some(("n1".to_owned(), process.clone())),
        };
        bucket::put(&store, &bucket::migrations(""), count, &e).expect("put");
    }

    // Another node takes over from it.
    let node = boot_fast(dir.path(), "n2");
    // Taken over: the record names this process, and its run catches up.
    let started = std::time::Instant::now();
    loop {
        let record = wait_for(&node, "m", "catching_up");
        if record["node_ephemeral_id"].as_str() != Some(process.as_str())
            && record["seal_generation"] == 2
        {
            break;
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(60),
            "never taken over: {record}"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let s = call(&node, "POST", "/_serverless/migrations/m/_signal/go", None);
    assert_eq!(s.status, 200, "{}", s.text());
    let record = wait_for(&node, "m", "cut_over");
    assert_eq!(
        record["seal_generation"], 2,
        "a new run of the seal: {record}"
    );
    let r = call(&node, "GET", "/_serverless/migrations/c", None);
    assert!(r.text().contains(r#""phase":"cancelled""#), "{}", r.text());
    let r = call(&node, "GET", "/_serverless/migrations/f", None);
    assert!(r.text().contains(r#""phase":"failed""#), "{}", r.text());
    let r = call(&node, "GET", "/_serverless/migrations/d", None);
    assert!(
        r.text().contains(r#""phase":"failed""#) && r.text().contains("could not be resumed"),
        "{}",
        r.text()
    );
    let r = call(&node, "GET", "/_serverless/migrations/w", None);
    assert!(
        r.text().contains("could not be resumed") && !r.text().contains("retry_at_millis"),
        "{}",
        r.text()
    );
    let r = call(&node, "GET", "/_serverless/migrations/s", None);
    assert!(r.text().contains(r#""phase":"cancelled""#), "{}", r.text());
    let s = entry(&store, "s").expect("an entry");
    assert_eq!(
        s.started_millis, lost.started_millis,
        "made the record's again"
    );
    // An entry is marked final just after its record ends, so each is
    // waited for.
    for id in ["m", "c", "f", "e", "d", "s", "w"] {
        let started = std::time::Instant::now();
        loop {
            let e = entry(&store, id).expect("an entry");
            if e.state == bucket::State::Final {
                break;
            }
            assert!(
                started.elapsed() < std::time::Duration::from_secs(30),
                "{id} never marked final: {e:?}"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    assert!(entry(&store, "x").is_none(), "past its grace");
    assert!(entry(&store, "y").is_some(), "in its grace");
}
