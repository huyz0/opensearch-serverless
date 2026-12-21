//! docs/specs/snapshot-delete: a shallow snapshot deleted over REST, as the
//! shell deletes one, at the request cost the budget table holds.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_testkit::budget;

use crate::snapshot_take::{TAKE, index, pinned, publish, repository, requests, rig, send};

fn taken() -> crate::snapshot_take::Rig {
    let r = rig(true);
    repository(&r, true);
    index(&r, "logs", "u1", 1);
    publish(&r, "logs", "u1", 0);
    assert_eq!(
        send(&r, "PUT", "/_snapshot/backups/daily", Some(TAKE)).status,
        200
    );
    r
}

#[test]
fn a_delete_releases_the_name_and_the_pin_and_the_name_can_be_taken_again() {
    let r = taken();
    assert!(pinned(&r, "logs", "u1"));
    let gone = send(&r, "DELETE", "/_snapshot/backups/daily", None);
    assert_eq!(gone.status, 200, "{}", gone.text());
    assert_eq!(gone.text(), r#"{"acknowledged":true}"#);
    assert_eq!(
        send(&r, "GET", "/_snapshot/backups/daily", None).status,
        404
    );
    assert!(!pinned(&r, "logs", "u1"), "a deleted snapshot pins nothing");
    // The repository holds no snapshot marker now, so it can go.
    assert_eq!(send(&r, "DELETE", "/_snapshot/backups", None).status, 200);
    repository(&r, true);
    assert_eq!(
        send(&r, "PUT", "/_snapshot/backups/daily", Some(TAKE)).status,
        200
    );
    assert!(pinned(&r, "logs", "u1"));
}

#[test]
fn deleting_what_is_not_there_is_404_and_a_second_delete_too() {
    let r = taken();
    let missing = send(&r, "DELETE", "/_snapshot/backups/nope", None);
    assert_eq!(missing.status, 404, "{}", missing.text());
    assert!(missing.text().contains("snapshot_missing_exception"));
    assert_eq!(
        send(&r, "DELETE", "/_snapshot/backups/daily", None).status,
        200
    );
    assert_eq!(
        send(&r, "DELETE", "/_snapshot/backups/daily", None).status,
        404
    );
}

#[test]
fn a_selector_or_a_bad_name_is_refused_and_a_switch_off_is_501() {
    let r = taken();
    assert_eq!(
        send(&r, "DELETE", "/_snapshot/backups/_all", None).status,
        501
    );
    assert_eq!(
        send(&r, "DELETE", "/_snapshot/backups/a,b", None).status,
        501
    );
    assert_eq!(
        send(&r, "DELETE", "/_snapshot/backups/_x", None).status,
        400
    );
    let off = rig(false);
    assert_eq!(
        send(&off, "DELETE", "/_snapshot/backups/daily", None).status,
        501
    );
}

#[test]
fn a_snapshot_that_copied_its_data_is_refused_and_left_alone() {
    let r = taken();
    let blobs = Arc::clone(&r.store) as Arc<dyn BlobStore>;
    let taker = oss_meta::SnapshotTaker::new(Arc::clone(&blobs), "");
    let draft = oss_format::SnapshotDraft {
        repo: "backups".into(),
        name: "standard".into(),
        uuid: "s".into(),
        storage_generation: Some("genBBBBBBBBBBBBBBBBBBB".into()),
        shallow: false,
        start_millis: 1,
        end_millis: 1,
        global_state: None,
        indices: Vec::new(),
    };
    taker.reserve(&draft, &mut vec![0u8; 1 << 16]).unwrap();
    let got = send(&r, "DELETE", "/_snapshot/backups/standard", None);
    assert_eq!(got.status, 501, "{}", got.text());
    assert_ne!(
        send(&r, "GET", "/_snapshot/backups/standard", None).status,
        404,
        "it is still there"
    );
}

#[test]
fn a_take_still_in_progress_can_be_deleted() {
    let r = rig(true);
    repository(&r, true);
    index(&r, "logs", "u1", 1);
    let blobs = Arc::clone(&r.store) as Arc<dyn BlobStore>;
    let taker = oss_meta::SnapshotTaker::new(Arc::clone(&blobs), "");
    let described = taker
        .describe(&r.descriptors, "logs", &mut vec![0u8; 1 << 16])
        .unwrap();
    let draft = oss_format::SnapshotDraft {
        repo: "backups".into(),
        name: "stuck".into(),
        uuid: "p".into(),
        storage_generation: Some("genCCCCCCCCCCCCCCCCCCC".into()),
        shallow: true,
        start_millis: 1,
        end_millis: 1,
        global_state: None,
        indices: vec![described.capture(Vec::new(), false)],
    };
    let mut value = vec![0u8; 1 << 16];
    let reservation = taker.reserve(&draft, &mut value).unwrap();
    taker
        .publish_marker(&reservation, &draft, &mut value)
        .unwrap();
    assert!(pinned(&r, "logs", "u1"));
    assert_eq!(
        send(&r, "DELETE", "/_snapshot/backups/stuck", None).status,
        200
    );
    assert!(!pinned(&r, "logs", "u1"));
    // The take that was running finds its capture gone, and cleans up.
    assert!(taker.finish(&reservation, &draft, &mut value).is_err());
    taker.abort(&reservation, &mut value).unwrap();
}

#[test]
fn a_delete_costs_what_the_spec_budgets() {
    let r = taken();
    let before = requests(&r);
    assert_eq!(
        send(&r, "DELETE", "/_snapshot/backups/daily", None).status,
        200
    );
    budget::check(
        "snapshot.delete.requests",
        requests(&r) - before,
        "a delete of one shallow snapshot",
    );
}

#[test]
fn catalog_pages_walk_published_snapshots() {
    let r = taken();
    assert_eq!(
        send(&r, "PUT", "/_snapshot/backups/weekly", Some(TAKE)).status,
        200
    );
    for path in ["/_cat/snapshots", "/_cat/snapshots/backups"] {
        let mut uri = format!("{path}?format=json&size=1");
        let mut seen = Vec::new();
        for _ in 0..5 {
            let before = requests(&r);
            let reply = send(&r, "GET", &uri, None);
            assert_eq!(reply.status, 200, "{uri}: {}", reply.text());
            assert!(requests(&r) - before <= 5);
            let value: serde_json::Value = serde_json::from_str(&reply.text()).unwrap();
            for row in value["snapshots"].as_array().unwrap() {
                assert_eq!(row["repository"], "backups");
                assert_eq!(row["status"], "SUCCESS");
                assert_eq!(row["total_shards"], "1");
                seen.push(row["id"].as_str().unwrap().to_string());
            }
            let Some(next) = value["next_token"].as_str() else {
                break;
            };
            uri = format!("{path}?format=json&size=1&next_token={next}");
        }
        seen.sort();
        assert_eq!(seen, ["daily", "weekly"]);
    }
    let selected = send(
        &r,
        "GET",
        "/_cat/snapshots?repository=backups&size=1&format=json",
        None,
    );
    let page: serde_json::Value = serde_json::from_str(&selected.text()).unwrap();
    let next = page["next_token"].as_str().unwrap();
    let before = requests(&r);
    for selector in ["", "repository=other&"] {
        let bad = send(
            &r,
            "GET",
            &format!("/_cat/snapshots?{selector}next_token={next}"),
            None,
        );
        assert_eq!(bad.status, 400, "{}", bad.text());
    }
    for query in ["size=0", "size=17", "next_token=bad"] {
        assert_eq!(
            send(&r, "GET", &format!("/_cat/snapshots?{query}"), None).status,
            400
        );
    }
    assert_eq!(before, requests(&r));
}

#[test]
fn catalog_pages_advance_across_empty_and_legacy_markers() {
    use oss_blob::{S3Op, SliceSource};
    let r = taken();
    let mut scratch = [0; 4096];
    let old = include_bytes!("../../../../fixtures/snapshots/snapshot-in-progress.json");
    for (key, bytes) in [
        ("snapshots/backups#", b"{}".as_slice()),
        ("snapshots/backups#daily-2", old.as_slice()),
    ] {
        r.store
            .put(key, &mut SliceSource::new(bytes), &mut scratch)
            .unwrap();
    }
    let path = "/_cat/snapshots/backups?format=json&size=1";
    let mut uri = path.to_owned();
    for expected in [None, Some("IN_PROGRESS"), Some("SUCCESS")] {
        let response = send(&r, "GET", &uri, None);
        assert_eq!(response.status, 200, "{uri} {}", response.text());
        let v: serde_json::Value = serde_json::from_str(&response.text()).unwrap();
        assert_eq!(v["snapshots"][0]["status"].as_str(), expected, "{v}");
        if expected == Some("IN_PROGRESS") {
            let row = &v["snapshots"][0];
            assert_eq!(row["start_epoch"], "1700000003");
            assert_eq!(row["start_time"], "22:13:23");
            assert_eq!(row["end_time"], "00:00:00");
            assert_eq!(row["indices"], "2");
            assert_eq!(row["successful_shards"], "1");
            assert_eq!(row["failed_shards"], "0");
            assert_eq!(row["total_shards"], "4");
        }
        if expected == Some("SUCCESS") {
            assert!(v["next_token"].is_null());
        } else {
            let next = v["next_token"].as_str().unwrap();
            uri = format!("{path}&next_token={next}");
        }
    }
    let key = oss_format::snapshot_state_key("", "backups", "daily-2").unwrap();
    r.store
        .create_register(&key, br#"{"_released":true}"#)
        .unwrap();
    let gets = r.store.meter().count(S3Op::Get);
    let lists = r.store.meter().count(S3Op::List);
    let response = send(
        &r,
        "GET",
        "/_cat/snapshots/backups?format=json&size=16&h=id,status",
        None,
    );
    let v: serde_json::Value = serde_json::from_str(&response.text()).unwrap();
    assert_eq!(
        v["snapshots"],
        serde_json::json!([{"id":"daily","status":"SUCCESS"}])
    );
    assert_eq!(r.store.meter().count(S3Op::Get) - gets, 3);
    assert_eq!(r.store.meter().count(S3Op::List) - lists, 2);
}

#[test]
fn catalog_pages_bound_cat_selectors_before_repository_reads() {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let r = taken();
    let path = "/_cat/snapshots/backups";
    let scope = oss_format::sha256_hex(&format!("{path}\0"));
    let token = URL_SAFE_NO_PAD.encode(format!("{scope}2:bad"));
    let before = requests(&r);
    for query in [
        format!("next_token={token}"),
        "repository=backups".to_owned(),
        format!("h={}id", "id,".repeat(16)),
        format!("s={}id", "id,".repeat(16)),
    ] {
        let reply = send(&r, "GET", &format!("{path}?{query}"), None);
        assert_eq!(reply.status, 400, "{query}: {}", reply.text());
    }
    assert_eq!(requests(&r), before);
    for field in ["h", "s"] {
        let uri = format!("{path}?{field}={}id", "id,".repeat(15));
        let reply = send(&r, "GET", &uri, None);
        assert_eq!(reply.status, 200, "{}", reply.text());
    }
}

#[test]
fn catalog_pages_accept_limits_and_reject_invalid_legacy_names() {
    use oss_blob::SliceSource;
    let old = include_str!("../../../../fixtures/snapshots/snapshot-finished.json");
    for (repo, name, valid) in [
        ("a".repeat(255), "b".repeat(255), true),
        ("_invalidrepo".to_owned(), "good".to_owned(), false),
        ("good".to_owned(), "_invalidname".to_owned(), false),
    ] {
        let r = taken();
        let record = old.replace("backups", &repo).replace("daily-1", &name);
        let key = format!("snapshots/{repo}#{name}");
        r.store
            .put(
                &key,
                &mut SliceSource::new(record.as_bytes()),
                &mut [0; 4096],
            )
            .unwrap();
        let response = send(&r, "GET", "/_cat/snapshots?format=json", None);
        if valid {
            assert_eq!(response.status, 200, "{}", response.text());
            let value: serde_json::Value = serde_json::from_str(&response.text()).unwrap();
            let row = value["snapshots"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["id"] == name)
                .unwrap();
            assert_eq!(row["end_epoch"], "1700000002");
            assert_eq!(row["duration"], "1000ms");
        } else {
            assert_eq!(response.status, 500, "{}", response.text());
        }
    }
}
