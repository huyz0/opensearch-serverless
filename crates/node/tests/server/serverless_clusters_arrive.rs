//! docs/specs/serverless-clusters, slot moves: the target follows an index
//! of a slot moving to it, and once the source sealed it, lands its last
//! commit and takes it, so after the flip it serves every document the
//! source acknowledged.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use oss_testkit::TempDir;

use crate::replication_follow::{boot, call, json};
use crate::support::Reply;

fn post(node: &oss_node::boot::Node, target: &str) -> Reply {
    call(node, "POST", target, None)
}

fn kind(reply: &Reply) -> String {
    json(reply)["error"]["type"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

fn maps(nodes: [&oss_node::boot::Node; 2], origins: &str, slots: &str) {
    for (node, this) in nodes.into_iter().zip(["a", "b"]) {
        crate::serverless_clusters_forward::map(node, this, origins, slots);
    }
}

fn write(node: &oss_node::boot::Node, from: u32, to: u32) {
    let mut bulk = String::new();
    for n in from..to {
        bulk.push_str(&format!(
            "{{\"index\":{{\"_index\":\"tenant-42_x\",\"_id\":\"d{n}\"}}}}\n{{\"n\":{n}}}\n"
        ));
    }
    let r = call(node, "POST", "/_bulk?refresh=true", Some(&bulk));
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(json(&r)["errors"], false, "{}", r.text());
}

// AC-32, AC-33
#[test]
fn a_target_lands_a_sealed_index_and_serves_it_after_the_flip() {
    let (dir_a, dir_b) = (TempDir::new("arrive-a"), TempDir::new("arrive-b"));
    let roots = dir_a.path().display().to_string();
    let a = boot(dir_a.path(), &[("OSS_NODE_ID", "na")]);
    let b = boot(
        dir_b.path(),
        &[
            ("OSS_NODE_ID", "nb"),
            ("OSS_REPLICATION_REMOTE_ROOTS", roots.as_str()),
        ],
    );
    // The stream reads a shard an hour after its first copy: what the
    // source writes after that reaches the target only by the land.
    let remote = format!(
        r#"{{"persistent":{{"cluster.remote.src.store.type":"fs","cluster.remote.src.store.root":"{roots}","serverless.replication.poll_millis":3600000,"serverless.replication.idle_max_millis":3600000}}}}"#
    );
    let r = call(&b, "PUT", "/_cluster/settings", Some(&remote));
    assert_eq!(r.status, 200, "{}", r.text());
    let origins = format!("a=http://{},b=http://{}", a.addr(), b.addr());
    maps([&a, &b], &origins, "1;_;0-16383=a");
    let r = call(
        &a,
        "PUT",
        "/tenant-42_x",
        Some(
            r#"{"settings":{"number_of_shards":2,"refresh_interval":"7s","analysis":{"analyzer":{"lower":{"type":"custom","tokenizer":"keyword","filter":["lowercase"]}}}},"mappings":{"properties":{"n":{"type":"integer"},"tag":{"type":"text","analyzer":"lower"}}}}"#,
        ),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    write(&a, 0, 20);

    let follow = "/_serverless/slot_moves/_follow?index=tenant-42_x&remote=src";
    let land = "/_serverless/slot_moves/_land?index=tenant-42_x";
    // Not moving here: no follow.
    let r = post(&b, follow);
    assert_eq!(r.status, 409, "{}", r.text());

    maps([&a, &b], &origins, "2;_;0-5000=a>b;5001-16383=a");
    let r = post(&b, follow);
    assert_eq!(r.status, 200, "{}", r.text());
    synced(dir_b.path());
    // Other names of the moving slot are still not created.
    let r = call(&a, "PUT", "/tenant-42_y", None);
    assert_eq!(r.status, 503, "{}", r.text());
    // The source writes on while the move is not frozen.
    write(&a, 20, 25);
    // Not frozen: no land.
    let r = post(&b, land);
    assert_eq!(r.status, 409, "{}", r.text());

    maps([&a, &b], &origins, "3;_;0-5000=a>b!;5001-16383=a");
    let r = post(&b, land);
    assert_eq!(r.status, 503, "{}", r.text());
    assert_eq!(
        kind(&r),
        "serverless_slot_unsealed_exception",
        "{}",
        r.text()
    );
    let r = post(&a, "/_serverless/slot_moves/_seal?index=tenant-42_x");
    assert_eq!(r.status, 200, "{}", r.text());
    let r = post(&b, land);
    assert_eq!(r.status, 200, "{}", r.text());
    // Asked again, it finishes what is left: nothing.
    let r = post(&b, land);
    assert_eq!(r.status, 200, "{}", r.text());

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis();
    let gained = now - 4_000_000;
    maps(
        [&a, &b],
        &origins,
        &format!("4;_;0-5000=b@{gained};5001-16383=a"),
    );
    for node in [&a, &b] {
        let r = call(node, "GET", "/tenant-42_x/_count", None);
        assert_eq!(r.status, 200, "{}", r.text());
        assert_eq!(json(&r)["count"], 25, "{}", r.text());
    }
    let r = call(
        &b,
        "PUT",
        "/tenant-42_x/_doc/late?refresh=true",
        Some(r#"{"n":99}"#),
    );
    assert!(r.status == 200 || r.status == 201, "{}", r.text());
    let r = call(&a, "GET", "/tenant-42_x/_count", None);
    assert_eq!(json(&r)["count"], 26, "{}", r.text());
    // The index keeps its settings and its analyzer across the move.
    let r = call(&b, "GET", "/tenant-42_x/_settings?flat_settings=true", None);
    let settings = &json(&r)["tenant-42_x"]["settings"];
    assert_eq!(settings["index.refresh_interval"], "7s", "{}", r.text());
    let r = call(
        &b,
        "PUT",
        "/tenant-42_x/_doc/tagged?refresh=true",
        Some(r#"{"tag":"MiXeD Case"}"#),
    );
    assert!(r.status == 200 || r.status == 201, "{}", r.text());
    let r = call(
        &b,
        "GET",
        "/tenant-42_x/_count?q=tag:%22mixed%20case%22",
        None,
    );
    assert_eq!(json(&r)["count"], 1, "{}", r.text());

    // AC-37: the source retires its sealed copy once the hold passed. The
    // flip above said b gained the slot 4,000 s ago; a week's hold has not
    // passed.
    let hold = |seconds: u32| {
        let body =
            format!(r#"{{"persistent":{{"serverless.clusters.retire_hold_seconds":{seconds}}}}}"#);
        let r = call(&a, "PUT", "/_cluster/settings", Some(&body));
        assert_eq!(r.status, 200, "{}", r.text());
    };
    let retire = "/_serverless/slot_moves/_retire?index=tenant-42_x";
    hold(604_800);
    let r = post(&a, retire);
    assert_eq!(r.status, 409, "{}", r.text());
    assert_eq!(
        kind(&r),
        "serverless_slot_retire_held_exception",
        "{}",
        r.text()
    );
    hold(3_900);
    let r = post(&a, "/_serverless/slot_moves/_retire?index=globex_x");
    assert_eq!(r.status, 409, "{}", r.text());
    // The source lists its copy among the names the target owns.
    let names = "/_serverless/slot_moves/_names?target=b&lo=3554&hi=3554";
    let r = call(&a, "GET", names, None);
    assert_eq!(
        json(&r)["names"],
        serde_json::json!([{"name": "tenant-42_x", "kind": "index", "outside": []}]),
        "{}",
        r.text()
    );
    let r = post(&a, retire);
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(json(&r)["retired"], true, "{}", r.text());
    let r = post(&a, retire);
    assert_eq!(json(&r)["retired"], false, "{}", r.text());
    // The listing is of raw catalog names, a deleted one until swept.
    let r = call(&a, "GET", "/_cat/indices?format=json", None);
    assert!(!r.text().contains("tenant-42_x"), "{}", r.text());
    // The target serves on, through either cluster.
    for node in [&a, &b] {
        let r = call(node, "GET", "/tenant-42_x/_count", None);
        assert_eq!(json(&r)["count"], 27, "{}", r.text());
    }
}

// AC-26, AC-34, AC-36
#[test]
fn a_move_called_off_drops_the_targets_copy_and_lifts_the_seal() {
    let (dir_a, dir_b) = (TempDir::new("drop-a"), TempDir::new("drop-b"));
    let roots = dir_a.path().display().to_string();
    let a = boot(dir_a.path(), &[("OSS_NODE_ID", "na")]);
    let b = boot(
        dir_b.path(),
        &[
            ("OSS_NODE_ID", "nb"),
            ("OSS_REPLICATION_REMOTE_ROOTS", roots.as_str()),
        ],
    );
    let remote = format!(
        r#"{{"persistent":{{"cluster.remote.src.store.type":"fs","cluster.remote.src.store.root":"{roots}"}}}}"#
    );
    let r = call(&b, "PUT", "/_cluster/settings", Some(&remote));
    assert_eq!(r.status, 200, "{}", r.text());
    let origins = format!("a=http://{},b=http://{}", a.addr(), b.addr());
    maps([&a, &b], &origins, "1;_;0-16383=a");
    let r = call(
        &a,
        "PUT",
        "/tenant-42_x",
        Some(r#"{"settings":{"number_of_shards":2}}"#),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    write(&a, 0, 10);

    let status = "/_serverless/slot_moves/_follow?index=tenant-42_x";
    let drop = "/_serverless/slot_moves/_drop?index=tenant-42_x";
    // Not moving here: nothing is dropped.
    let r = post(&b, drop);
    assert_eq!(r.status, 409, "{}", r.text());
    maps([&a, &b], &origins, "2;_;0-5000=a>b;5001-16383=a");
    // No follow made a copy yet: nothing of the move's to drop.
    let r = post(&b, drop);
    assert_eq!(r.status, 404, "{}", r.text());
    // The source keeps a moving index: a delete would leave the target a
    // copy of an index gone here.
    let r = call(&a, "DELETE", "/tenant-42_x", None);
    assert_eq!(r.status, 503, "{}", r.text());
    // The listing keeps to the slots asked about: tenant-42 is slot 3554.
    let names = "/_serverless/slot_moves/_names?target=b";
    let r = call(&a, "GET", &format!("{names}&lo=3554&hi=3554"), None);
    assert_eq!(
        json(&r)["names"],
        serde_json::json!([{"name": "tenant-42_x", "kind": "index", "outside": []}]),
        "{}",
        r.text()
    );
    let r = call(&a, "GET", &format!("{names}&lo=0&hi=3553"), None);
    assert_eq!(json(&r)["names"], serde_json::json!([]), "{}", r.text());
    let r = call(&a, "GET", &format!("{names}&lo=9&hi=8"), None);
    assert_eq!(r.status, 400, "{}", r.text());
    let r = post(
        &b,
        "/_serverless/slot_moves/_follow?index=tenant-42_x&remote=src",
    );
    assert_eq!(r.status, 200, "{}", r.text());
    synced(dir_b.path());
    // The target reads its own follow; `_status` would go to the source.
    let r = call(&b, "GET", status, None);
    assert_eq!(json(&r)["status"], "SYNCING", "{}", r.text());
    maps([&a, &b], &origins, "3;_;0-5000=a>b!;5001-16383=a");
    let r = post(&a, "/_serverless/slot_moves/_seal?index=tenant-42_x");
    assert_eq!(r.status, 200, "{}", r.text());

    // Called off: the copy goes, the seal is lifted, the slot goes back.
    let r = post(&b, drop);
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(json(&r)["dropped"], true, "{}", r.text());
    let r = post(&b, drop);
    assert_eq!(json(&r)["dropped"], false, "{}", r.text());
    let r = call(&b, "GET", status, None);
    assert_eq!(
        json(&r)["status"],
        "REPLICATION NOT IN PROGRESS",
        "{}",
        r.text()
    );
    let r = post(
        &a,
        "/_serverless/slot_moves/_seal?index=tenant-42_x&lift=true",
    );
    assert_eq!(r.status, 200, "{}", r.text());
    maps([&a, &b], &origins, "4;_;0-5000=a>b;5001-16383=a");
    maps([&a, &b], &origins, "5;_;0-16383=a");
    write(&a, 10, 15);
    for node in [&a, &b] {
        let r = call(node, "GET", "/tenant-42_x/_count", None);
        assert_eq!(json(&r)["count"], 15, "{}", r.text());
    }
    // The name was b's copy only on b: a's index is untouched, b holds none.
    let r = call(&b, "GET", "/_cat/indices?format=json", None);
    assert!(!r.text().contains("tenant-42_x"), "{}", r.text());

    // AC-37: a copy that no move sealed is never retired, even once the
    // map gives its slot away.
    let retire = "/_serverless/slot_moves/_retire?index=tenant-42_x";
    let r = post(&a, retire);
    assert_eq!(r.status, 409, "{}", r.text());
    maps([&a, &b], &origins, "6;_;0-5000=a>b;5001-16383=a");
    maps([&a, &b], &origins, "7;_;0-5000=a>b!;5001-16383=a");
    maps([&a, &b], &origins, "8;_;0-5000=b@1;5001-16383=a");
    let r = post(&a, retire);
    assert_eq!(r.status, 409, "{}", r.text());
    assert!(r.text().contains("not sealed"), "{}", r.text());
    assert_eq!(
        kind(&r),
        "serverless_slot_unsealed_exception",
        "{}",
        r.text()
    );
    let r = call(&a, "GET", "/_cat/indices?format=json", None);
    assert!(r.text().contains("tenant-42_x"), "{}", r.text());
}

/// Waits until the target's follow ended its first copy, by its record.
pub(crate) fn synced(root: &std::path::Path) {
    synced_named(root, "tenant-42_x");
}

/// Waits until the follow into `name` syncs.
pub(crate) fn synced_named(root: &std::path::Path, name: &str) {
    let record = root.join("replications").join(name);
    let started = std::time::Instant::now();
    loop {
        // A register file is its 8-byte generation, then the value.
        // A record is far below this.
        let mut buf = [0u8; 4096];
        let read = std::fs::File::open(&record)
            .and_then(|mut file| std::io::Read::read(&mut file, &mut buf))
            .unwrap_or(0);
        let bytes = &buf[..read];
        let text = String::from_utf8_lossy(bytes.get(8..).unwrap_or_default());
        if text.contains("\"syncing\"") {
            return;
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(60),
            "no syncing record at {}: {text}",
            record.display()
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}
