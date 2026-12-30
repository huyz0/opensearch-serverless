//! docs/specs/index-migration AC-7 through a booted node's routes: a
//! cancelled run resumed under its id copies again and sweeps the target of
//! what the source deleted, or moved out of the subset, while no run read
//! it; a run that is running or cut over is not resumed.

use oss_testkit::TempDir;

use super::{alias_members, boot, call, count, indices, json, wait_for};

#[test]
fn a_resumed_run_sweeps_the_target_and_cuts_over() {
    let dir = TempDir::new("migration-resume");
    let node = boot(dir.path());
    indices(&node);
    let missing = call(&node, "POST", "/_serverless/migrations/none/_resume", None);
    assert_eq!(missing.status, 404, "{}", missing.text());
    let body =
        r#"{"source":"src","target":"dst","query":{"term":{"tenant":"a"}},"wait_for_signal":"go"}"#;
    let r = call(&node, "POST", "/_serverless/migrations/sub", Some(body));
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&node, "sub", "catching_up");
    let running = call(&node, "POST", "/_serverless/migrations/sub/_resume", None);
    assert_eq!(running.status, 409, "{}", running.text());
    assert!(
        running.text().contains("runs on this node"),
        "{}",
        running.text()
    );
    let c = call(&node, "POST", "/_serverless/migrations/sub/_cancel", None);
    assert_eq!(c.status, 200, "{}", c.text());
    wait_for(&node, "sub", "cancelled");
    assert_eq!(count(&node, "dst", "{}"), 15, "the subset was copied");

    // With no run reading: two of the subset deleted, one moved out of it,
    // one moved in.
    let changes = concat!(
        "{\"delete\":{\"_index\":\"src\",\"_id\":\"d0\"}}\n",
        "{\"delete\":{\"_index\":\"src\",\"_id\":\"d2\"}}\n",
        "{\"index\":{\"_index\":\"src\",\"_id\":\"d4\"}}\n{\"tenant\":\"b\"}\n",
        "{\"index\":{\"_index\":\"src\",\"_id\":\"d5\"}}\n{\"tenant\":\"a\"}\n",
    );
    let w = call(&node, "POST", "/_bulk?refresh=true", Some(changes));
    assert_eq!(json(&w)["errors"], false, "{}", w.text());

    let r = super::resume_when_free(&node, "sub");
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(json(&r), serde_json::json!({"accepted": true}));
    wait_for(&node, "sub", "catching_up");
    let s = call(
        &node,
        "POST",
        "/_serverless/migrations/sub/_signal/go",
        None,
    );
    assert_eq!(s.status, 200, "{}", s.text());
    let record = wait_for(&node, "sub", "cut_over");
    assert_eq!(
        record["seal_generation"], 2,
        "a new run of the seal: {record}"
    );
    assert_eq!(alias_members(&node), ["dst"]);
    assert_eq!(count(&node, "dst", "{}"), 13, "{record}");
    for (id, there) in [
        ("d0", false),
        ("d2", false),
        ("d4", false),
        ("d5", true),
        ("d6", true),
    ] {
        let got = call(&node, "GET", &format!("/dst/_doc/{id}"), None);
        assert_eq!(got.status == 200, there, "{id}: {}", got.text());
    }
    let again = call(&node, "POST", "/_serverless/migrations/sub/_resume", None);
    assert_eq!(again.status, 409, "{}", again.text());
    assert!(
        again.text().contains("already cut over"),
        "{}",
        again.text()
    );
}

/// A run whose seal shows it reached its cutover, though its record never
/// said so, is refused a resume, and again on a retry.
#[test]
fn a_run_that_sealed_itself_is_refused_a_resume_every_time() {
    use oss_blob::FsStore;
    use oss_node::writer::migrate::seal;
    let dir = TempDir::new("migration-resume-sealed");
    let node = boot(dir.path());
    indices(&node);
    let body = r#"{"source":"src","target":"dst","wait_for_signal":"go"}"#;
    let r = call(&node, "POST", "/_serverless/migrations/m", Some(body));
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&node, "m", "catching_up");
    let c = call(&node, "POST", "/_serverless/migrations/m/_cancel", None);
    assert_eq!(c.status, 200, "{}", c.text());
    let record = wait_for(&node, "m", "cancelled");
    let generation = record["seal_generation"].as_u64().expect("a generation");
    // The run's cutover sealed it before its record could say so.
    let store = FsStore::new(dir.path()).expect("opens");
    let settings = json(&call(&node, "GET", "/dst/_settings", None));
    let target = settings["dst"]["settings"]["index"]["uuid"]
        .as_str()
        .expect("uuid")
        .to_owned();
    assert_eq!(
        seal::close(&store, ("", &target), generation, None),
        Ok(true)
    );
    // The run writes its record `cancelled` and then leaves the node's
    // running set: a resume in between is refused as overlapping it.
    let started = std::time::Instant::now();
    while call(&node, "POST", "/_serverless/migrations/m/_resume", None)
        .text()
        .contains("already reads or writes")
    {
        assert!(started.elapsed() < std::time::Duration::from_secs(30));
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    for attempt in 0..2 {
        let r = call(&node, "POST", "/_serverless/migrations/m/_resume", None);
        assert_eq!(r.status, 409, "try {attempt}: {}", r.text());
        assert!(
            r.text().contains("reached its cutover"),
            "try {attempt}: {}",
            r.text()
        );
    }
    let (after, _) = seal::read(&store, "", &target)
        .expect("reads")
        .expect("a seal");
    assert_eq!(
        (after.epoch, after.sealed),
        (generation, generation),
        "nothing moved"
    );
}

/// Records written as a stopped run left them are refused a resume, each
/// with why: one that never named its seal, one whose run never said where
/// it runs, and one whose source is no longer the index it started from.
#[test]
fn a_resume_is_refused_for_a_run_that_cannot_go_on() {
    use oss_blob::FsStore;
    use oss_node::writer::migrate::record::{self, Phase, Record};
    let dir = TempDir::new("migration-resume-refused");
    let node = boot(dir.path());
    indices(&node);
    let store = FsStore::new(dir.path()).expect("opens");
    let settings = json(&call(&node, "GET", "/src/_settings", None));
    let source_uuid = settings["src"]["settings"]["index"]["uuid"]
        .as_str()
        .expect("uuid")
        .to_owned();
    let stopped = Record {
        id: String::new(),
        source: "src".into(),
        source_uuid,
        target: "dst".into(),
        query: None,
        wait_for_signal: None,
        phase: Phase::Failed,
        reason: Some("stopped".into()),
        copied: 0,
        tail: 0,
        started_millis: 1,
        node: Some("gone".into()),
        ephemeral: Some("gone-1".into()),
        seal: Some(1),
        cancel_requested: false,
        signals: Vec::new(),
        attempts: 0,
        retry_at_millis: None,
        queued: false,
    };
    let cases = [
        (
            Record {
                id: "unsealed".into(),
                seal: None,
                ..stopped.clone()
            },
            409,
            "stopped before it copied anything",
        ),
        (
            Record {
                id: "nowhere".into(),
                phase: Phase::Copying,
                node: None,
                ephemeral: None,
                ..stopped.clone()
            },
            409,
            "has not said where it runs yet",
        ),
        (
            Record {
                id: "replaced".into(),
                source_uuid: "an-older-src".into(),
                ..stopped.clone()
            },
            400,
            "was deleted and created again",
        ),
    ];
    for (r, status, why) in cases {
        let id = r.id.clone();
        assert!(record::create(&store, "", &r).expect("writes").is_some());
        let reply = call(
            &node,
            "POST",
            &format!("/_serverless/migrations/{id}/_resume"),
            None,
        );
        assert_eq!(reply.status, status, "{id}: {}", reply.text());
        assert!(reply.text().contains(why), "{id}: {}", reply.text());
    }
}
