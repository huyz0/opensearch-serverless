use super::{Rig, call, rig_with, roomy, seed, send};
use oss_blob::{BlobStore, S3Op, SliceSource};
use oss_format::{
    SnapshotDraft, SnapshotState, sha256_hex, snapshot_marker_prefixes, snapshot_state_key,
};
use oss_meta::{SnapshotTaker, new_id};
use std::sync::Arc;

fn marker(repo: &str, name: &str) -> String {
    let [_, prefix] = snapshot_marker_prefixes("", repo).expect("prefix");
    let hash = sha256_hex(&format!("{repo}#{name}"));
    format!("{prefix}{hash}#{}", new_id().expect("generation"))
}

fn put(r: &Rig, key: &str, bytes: &[u8]) {
    r.store
        .put(key, &mut SliceSource::new(bytes), &mut [0u8; 64])
        .expect("marker");
}

fn release(r: &Rig, repo: &str, name: &str) {
    let state = snapshot_state_key("", repo, name).expect("state key");
    r.store
        .create_register(&state, SnapshotState::released_value())
        .expect("released register");
}

fn held(r: &Rig, name: &str) -> String {
    let store = Arc::clone(&r.store) as Arc<dyn BlobStore>;
    let taker = SnapshotTaker::new(store, "");
    let mut buf = vec![0; 4096];
    let draft = SnapshotDraft {
        repo: "backups".into(),
        name: name.into(),
        uuid: new_id().expect("uuid"),
        storage_generation: Some(new_id().expect("generation")),
        shallow: true,
        start_millis: 1,
        end_millis: 1,
        global_state: None,
        indices: Vec::new(),
    };
    let reservation = taker.reserve(&draft, &mut buf).expect("reserve");
    taker
        .publish_marker(&reservation, &draft, &mut buf)
        .expect("marker");
    format!("snapshots/{}", reservation.marker())
}

#[test]
fn cleanup_removes_only_proven_obsolete_generations() {
    let r = rig_with(roomy());
    seed(&r);
    let old = marker("backups", "deleted");
    let superseded = marker("backups", "retaken");
    let active = held(&r, "retaken");
    let unknown = marker("backups", "unknown");
    let malformed = marker("backups", "broken");
    let foreign = marker("elsewhere", "deleted");
    let legacy = "snapshots/backups#legacy";
    release(&r, "backups", "deleted");
    release(&r, "elsewhere", "deleted");
    r.store
        .create_register(
            &snapshot_state_key("", "backups", "broken").unwrap(),
            b"malformed",
        )
        .unwrap();
    put(&r, &old, b"old");
    put(&r, &superseded, b"superseded");
    for key in [&unknown, &malformed, &foreign, legacy] {
        put(&r, key, b"preserved");
    }
    let meter = r.store.meter();
    let list = meter.count(S3Op::List);
    let get = meter.count(S3Op::Get);
    let delete = meter.count(S3Op::Delete);
    let put_before = meter.count(S3Op::Put);
    let result = send(
        &r,
        "POST",
        "/_snapshot/backups/_cleanup?timeout=1s&cluster_manager_timeout=2s",
        Some(r#"{"unused":true}"#),
    );
    assert_eq!(result.status, 200, "{}", result.text());
    assert_eq!(
        result.text(),
        r#"{"results":{"deleted_bytes":13,"deleted_blobs":2}}"#
    );
    assert_eq!(meter.count(S3Op::List) - list, 1);
    assert_eq!(meter.count(S3Op::Get) - get, 6);
    assert_eq!(meter.count(S3Op::Delete) - delete, 1);
    assert_eq!(meter.count(S3Op::Put), put_before);
    for key in [&old, &superseded] {
        assert!(r.store.head(key).unwrap().is_none(), "{key}");
    }
    for key in [&active, &unknown, &malformed, &foreign, legacy] {
        assert!(r.store.head(key).unwrap().is_some(), "{key}");
    }
    assert_eq!(
        call(&r, "POST", "/_snapshot/backups/_cleanup?master_timeout=1s").text(),
        r#"{"results":{"deleted_bytes":0,"deleted_blobs":0}}"#
    );
    assert_eq!(meter.count(S3Op::Delete) - delete, 1);
}

#[test]
fn cleanup_validates_time_options_before_repository_lookup() {
    use serde_json::Value;

    let r = rig_with(roomy());
    let meter = r.store.meter();
    let before = meter.count(S3Op::Get);
    let result = call(
        &r,
        "POST",
        "/_snapshot/missing/_cleanup?timeout=abcms&typo=1",
    );
    let json: Value = serde_json::from_str(&result.text()).unwrap();
    assert_eq!(result.status, 400);
    assert_eq!(json["error"]["reason"], "failed to parse [abcms]");
    assert_eq!(
        json["error"]["caused_by"]["type"],
        "number_format_exception"
    );
    let result = call(
        &r,
        "POST",
        "/_snapshot/missing/_cleanup?master_timeout=1s&cluster_manager_timeout=2s",
    );
    assert_eq!(result.status, 400);
    assert!(
        result
            .text()
            .contains("Please only use one of the request parameters")
    );
    let result = call(&r, "POST", "/_snapshot/missing/_cleanup?typo=1");
    assert_eq!(result.status, 400);
    assert!(result.text().contains("unrecognized parameter: [typo]"));
    assert_eq!(meter.count(S3Op::Get), before);
    let result = call(&r, "POST", "/_snapshot/missing/_cleanup");
    assert_eq!(result.status, 404);
    assert!(result.text().contains("repository_missing_exception"));
    assert_eq!(meter.count(S3Op::Get) - before, 1);
    assert_eq!(meter.count(S3Op::List), 0);
}

#[test]
fn cleanup_refuses_an_overfull_marker_page_before_reading_or_deleting_markers() {
    let r = rig_with(roomy());
    seed(&r);
    let [_, prefix] = snapshot_marker_prefixes("", "backups").unwrap();
    for n in 0..=oss_meta::MAX_SNAPSHOT_MARKERS {
        put(
            &r,
            &format!("{prefix}{n:064x}#{}", new_id().unwrap()),
            b"marker",
        );
    }
    let meter = r.store.meter();
    let before = meter.count(S3Op::Get);
    let result = call(&r, "POST", "/_snapshot/backups/_cleanup");
    assert_eq!(result.status, 500);
    assert!(result.text().contains("too_many_snapshots_to_check"));
    assert_eq!(meter.count(S3Op::Get) - before, 1);
    assert_eq!(meter.count(S3Op::List), 1);
    assert_eq!(meter.count(S3Op::Delete), 0);
}

#[test]
fn readonly_and_stock_repository_refusals_do_not_list() {
    let r = rig_with(roomy());
    for (name, settings, status, reason) in [
        (
            "readonly",
            r#"{"readonly":true}"#,
            500,
            "[readonly] cannot run cleanup on readonly repository",
        ),
        (
            "stock",
            r#"{"format":"stock","bucket":"other","base_path":"snapshots"}"#,
            501,
            "unsupported_snapshot_storage",
        ),
    ] {
        put(
            &r,
            &format!("repositories/{name}"),
            format!(r#"{{"name":"{name}","type":"fs","created_at":1,"settings":{settings}}}"#)
                .as_bytes(),
        );
        let result = call(&r, "POST", &format!("/_snapshot/{name}/_cleanup"));
        assert_eq!(result.status, status, "{}", result.text());
        assert!(result.text().contains(reason), "{}", result.text());
    }
    assert_eq!(r.store.meter().count(S3Op::List), 0);
    assert_eq!(r.store.meter().count(S3Op::Delete), 0);
}
