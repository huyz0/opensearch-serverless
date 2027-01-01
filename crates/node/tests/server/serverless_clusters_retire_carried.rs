//! docs/specs/serverless-clusters AC-44: the source's automatic retire
//! deletes the aliases and data streams a move carried, with their members
//! and a stream's backing indices, and leaves one naming an index the move
//! did not take.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use oss_blob::{BlobStore, FsStore};
use oss_testkit::TempDir;

use crate::serverless_clusters_forward::map;
use crate::serverless_clusters_retire_job::{boot, flipped_at, json, ok, slots};

// AC-44
#[test]
fn the_retire_deletes_the_aliases_and_streams_a_move_took() {
    let dir = TempDir::new("retire-carried");
    let a = boot(dir.path());
    let origins = format!("a=http://{},b=http://127.0.0.1:1", a.addr());
    let slot = oss_format::slot_of(oss_format::tenant_key("tenant-42_x", "_"));
    map(&a, "a", &origins, &slots(1, slot, "a"));
    for name in ["tenant-42_x", "tenant-42_y"] {
        ok(&a, "PUT", &format!("/{name}"), None);
    }
    let actions = r#"{"actions":[
        {"add":{"index":"tenant-42_x","alias":"tenant-42_all","is_write_index":true}},
        {"add":{"index":"tenant-42_x","alias":"tenant-42_mixed"}},
        {"add":{"index":"tenant-42_y","alias":"tenant-42_mixed"}}]}"#;
    ok(&a, "POST", "/_aliases", Some(actions));
    let template = r#"{"index_patterns":["tenant-42_logs*"],"data_stream":{},"priority":5}"#;
    ok(&a, "PUT", "/_index_template/logs", Some(template));
    ok(&a, "PUT", "/_data_stream/tenant-42_logs", None);
    let stream = json(&ok(&a, "GET", "/_data_stream/tenant-42_logs", None));
    let backing = stream["data_streams"][0]["indices"][0]["index_name"]
        .as_str()
        .unwrap_or_else(|| panic!("a backing index: {stream}"))
        .to_owned();
    let taken = ok(
        &a,
        "POST",
        &format!("/_serverless/slot_moves/_record?lo={slot}&hi={slot}&target=b&run=r1"),
        None,
    );
    let id = json(&taken)["id"].as_str().expect("id").to_owned();
    map(&a, "a", &origins, &slots(2, slot, "a>b"));
    map(&a, "a", &origins, &slots(3, slot, "a>b!"));
    let stepped = |step: &str| {
        let path = format!("/_serverless/slot_moves/_record/_step?id={id}&run=r1&step={step}");
        ok(&a, "POST", &path, None)
    };
    stepped("frozen");
    // The move takes tenant-42_x and the backing index, not tenant-42_y.
    let seal = "/_serverless/slot_moves/_seal?index=";
    for name in ["tenant-42_x", backing.as_str()] {
        ok(&a, "POST", &format!("{seal}{name}&move={id}"), None);
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_millis();
    let long_ago = now.saturating_sub(4_000_000);
    let flipped = slots(4, slot, &format!("b@{long_ago}"));
    map(&a, "a", &origins, &flipped);
    stepped("flipped");
    flipped_at(dir.path(), long_ago);
    map(&a, "a", &origins, &flipped.replacen('4', "5", 1));
    let record = format!("/_serverless/slot_moves/_record?id={id}");
    let started = Instant::now();
    let ended = loop {
        let read = json(&ok(&a, "GET", &record, None));
        if read["step"] == "retired" {
            break read;
        }
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "not retired: {read}"
        );
        std::thread::sleep(Duration::from_millis(200));
    };
    // Retired: tenant-42_x, the backing index, tenant-42_all and the
    // stream. Left: tenant-42_y, and tenant-42_mixed, which names it.
    assert_eq!(ended["retire"]["retired"], 4, "{ended}");
    assert_eq!(ended["retire"]["left"], 2, "{ended}");
    let names = ended["retire"]["left_names"].to_string();
    assert!(names.contains("tenant-42_mixed"), "{ended}");
    assert!(names.contains("tenant-42_y"), "{ended}");
    // Read from the store: the carried records are gone, the other stands.
    assert_eq!(kind(dir.path(), "tenant-42_all"), "gone");
    assert_eq!(kind(dir.path(), "tenant-42_logs"), "gone");
    assert_eq!(kind(dir.path(), &backing), "gone");
    assert_eq!(kind(dir.path(), "tenant-42_mixed"), "alias");
    assert_eq!(kind(dir.path(), "tenant-42_y"), "index");
}

/// What `name`'s catalog register holds: "index", "alias" or "gone".
fn kind(root: &std::path::Path, name: &str) -> &'static str {
    let store = FsStore::new(root).expect("store");
    let mut buf = vec![0u8; 64 << 10];
    let Some(read) = store
        .read_register(&format!("indices/{name}"), &mut buf)
        .expect("reads")
    else {
        return "gone";
    };
    match oss_format::NameRecord::parse(&buf[..read.len]).expect("a record") {
        oss_format::NameRecord::Index(_) => "index",
        oss_format::NameRecord::Alias(_) => "alias",
        oss_format::NameRecord::Tombstone(_) => "gone",
    }
}
