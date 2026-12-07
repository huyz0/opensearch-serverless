//! Snapshot Status over a node's store and real HTTP router.

use super::{call, rig_with, roomy, seed};
use oss_blob::{BlobStore, S3Op};
use serde_json::Value;

#[test]
fn snapshot_status_reads_named_captures_without_listing() {
    let r = rig_with(roomy());
    seed(&r);
    let before = r.store.meter().count(S3Op::Get);
    let listed = r.store.meter().count(S3Op::List);
    let got = call(&r, "GET", "/_snapshot/backups/daily-1/_status");
    assert_eq!(got.status, 200, "{}", got.text());
    let value: Value = serde_json::from_str(&got.text()).expect("snapshot status JSON");
    let found = &value["snapshots"][0];
    assert_eq!(found["snapshot"], "daily-1");
    assert_eq!(found["repository"], "backups");
    assert_eq!(found["state"], "SUCCESS");
    assert!(found["indices"].is_object(), "{value}");
    assert_eq!(r.store.meter().count(S3Op::Get) - before, 2);
    assert_eq!(r.store.meter().count(S3Op::List), listed);
}

#[test]
fn snapshot_status_supports_empty_running_lists_and_validates_selectors() {
    let r = rig_with(roomy());
    for path in ["/_snapshot/_status", "/_snapshot/absent/_status"] {
        let got = call(&r, "GET", path);
        assert_eq!(
            (got.status, got.text().as_str()),
            (200, r#"{"snapshots":[]}"#)
        );
    }
    let before = r.store.meter().count(S3Op::Get);
    let listed = r.store.meter().count(S3Op::List);
    let invalid = call(&r, "GET", "/_snapshot/_status?index=some-index");
    assert_eq!(invalid.status, 400);
    assert!(
        invalid
            .text()
            .contains("index list filter is supported only when a single")
    );
    assert_eq!(r.store.meter().count(S3Op::Get), before);
    assert_eq!(r.store.meter().count(S3Op::List), listed);
}

#[test]
fn snapshot_status_filters_indices_and_reports_stock_errors() {
    let r = rig_with(roomy());
    seed(&r);
    let details = call(&r, "GET", "/_snapshot/backups/daily-1/_status");
    let details: Value = serde_json::from_str(&details.text()).expect("snapshot status JSON");
    let found = &details["snapshots"][0];
    assert_eq!(
        found["stats"]["total"],
        serde_json::json!({"file_count": 2, "size_in_bytes": 150})
    );
    assert_eq!(found["indices"]["logs"]["shards"]["0"]["stage"], "DONE");
    let index = found["indices"]
        .as_object()
        .expect("indices object")
        .keys()
        .next()
        .expect("an index");
    let indexed = call(
        &r,
        "GET",
        &format!("/_snapshot/backups/daily-1/{index}/_status?index=ignored"),
    );
    assert_eq!(indexed.status, 200, "{}", indexed.text());
    let indexed: Value = serde_json::from_str(&indexed.text()).expect("filtered status");
    assert_eq!(
        indexed["snapshots"][0]["indices"]
            .as_object()
            .expect("indices")
            .len(),
        1
    );
    assert_eq!(
        indexed["snapshots"][0]["indices"][index],
        found["indices"][index]
    );

    for (path, expected) in [
        (
            "/_snapshot/absent/daily-1/_status?ignore_unavailable=true",
            "repository_missing_exception",
        ),
        (
            "/_snapshot/backups/absent/_status",
            "snapshot_missing_exception",
        ),
        (
            "/_snapshot/backups/daily-1/absent/_status",
            "index_not_found_exception",
        ),
    ] {
        let missing = call(&r, "GET", path);
        assert_eq!(missing.status, 404, "{}", missing.text());
        assert!(missing.text().contains(expected), "{}", missing.text());
    }
    let missing = call(
        &r,
        "GET",
        "/_snapshot/_status?repository=backups&snapshot=absent&ignore_unavailable=true",
    );
    assert_eq!(
        (missing.status, missing.text().as_str()),
        (200, r#"{"snapshots":[]}"#)
    );
    let repeated = call(
        &r,
        "GET",
        "/_snapshot/backups/daily-1/absent,absent/_status",
    );
    assert_eq!(repeated.status, 404, "{}", repeated.text());
    assert!(
        repeated
            .text()
            .contains("no such index [absent and possibly more indices]"),
        "{}",
        repeated.text()
    );
    let invalid = call(&r, "GET", "/_snapshot/_status?cluster_manager_timeout=bad");
    assert_eq!(invalid.status, 400, "{}", invalid.text());
    assert!(
        invalid.text().contains("number_format_exception"),
        "{}",
        invalid.text()
    );
    let body = super::send(&r, "GET", "/_snapshot/_status", Some("{}"));
    assert_eq!(
        (body.status, body.text().as_str()),
        (200, r#"{"snapshots":[]}"#)
    );
    let source = call(
        &r,
        "GET",
        "/_snapshot/_status?source=%7B%7D&source_content_type=application%2Fjson",
    );
    assert_eq!(source.status, 400, "{}", source.text());
}

#[test]
fn snapshot_status_inventories_published_markers_and_bounds_each_repository() {
    use oss_blob::SliceSource;
    use oss_format::{IndexCapture, SnapshotDraft, sha256_hex};
    use oss_meta::SnapshotTaker;

    let r = rig_with(roomy());
    let taker = SnapshotTaker::new(r.store.clone(), "");
    let capture = SnapshotDraft {
        repo: "backups".into(),
        name: "daily-2".into(),
        uuid: "snapuuid00000000000002".into(),
        storage_generation: Some("0123456789012345678901".into()),
        shallow: true,
        start_millis: 1000,
        end_millis: 0,
        global_state: None,
        indices: vec![IndexCapture {
            name: "metrics".into(),
            uuid: "uuidmetrics00000000B".into(),
            number_of_shards: 3,
            mapping: None,
            settings: None,
            shards: Vec::new(),
            failed_shards: Vec::new(),
            aliases: Vec::new(),
            aliases_truncated: false,
        }],
    };
    let mut scratch = [0; 4096];
    let reservation = taker.reserve(&capture, &mut scratch).expect("reserve name");
    let before_publish = call(&r, "GET", "/_snapshot/_status");
    assert_eq!(
        (before_publish.status, before_publish.text().as_str()),
        (200, r#"{"snapshots":[]}"#)
    );
    taker
        .publish_marker(&reservation, &capture, &mut scratch)
        .expect("publish marker");

    let stale = format!(
        "snapshots/v2-{}#{}#0123456789012345678902",
        sha256_hex("backups"),
        sha256_hex("backups#daily-2")
    );
    r.store
        .put(&stale, &mut SliceSource::new(b"{}"), &mut scratch)
        .expect("stale marker");

    let gets = r.store.meter().count(S3Op::Get);
    let lists = r.store.meter().count(S3Op::List);
    let got = call(&r, "GET", "/_snapshot/backups/_status");
    assert_eq!(got.status, 200, "{}", got.text());
    let answer: Value = serde_json::from_str(&got.text()).expect("status JSON");
    assert_eq!(answer["snapshots"].as_array().expect("snapshots").len(), 1);
    assert_eq!(answer["snapshots"][0]["snapshot"], "daily-2");
    assert_eq!(answer["snapshots"][0]["state"], "STARTED");
    assert_eq!(answer["snapshots"][0]["shards_stats"]["started"], 3);
    assert_eq!(r.store.meter().count(S3Op::Get) - gets, 2);
    assert_eq!(r.store.meter().count(S3Op::List) - lists, 2);

    for n in 0..oss_meta::MAX_SNAPSHOT_STATUS_CANDIDATES {
        let key = format!("snapshots/unrelated#retained-{n}");
        r.store
            .put(&key, &mut SliceSource::new(b"{}"), &mut scratch)
            .expect("seed unrelated marker");
    }
    let gets = r.store.meter().count(S3Op::Get);
    let lists = r.store.meter().count(S3Op::List);
    let scoped = call(&r, "GET", "/_snapshot/backups/_status");
    assert_eq!((scoped.status, scoped.text()), (200, got.text()));
    assert_eq!(r.store.meter().count(S3Op::Get) - gets, 2);
    assert_eq!(r.store.meter().count(S3Op::List) - lists, 2);

    let gets = r.store.meter().count(S3Op::Get);
    let lists = r.store.meter().count(S3Op::List);
    let capped = call(&r, "GET", "/_snapshot/_status");
    assert_eq!(capped.status, 429, "{}", capped.text());
    assert_eq!(r.store.meter().count(S3Op::Get), gets);
    assert_eq!(r.store.meter().count(S3Op::List) - lists, 1);
}

#[test]
fn snapshot_status_uses_the_stock_cluster_action() {
    use oss_node::security_authz::{Rule, rule_of};
    use oss_rest::Method;
    for route in [
        "/_snapshot/_status",
        "/_snapshot/{repository}/_status",
        "/_snapshot/{repository}/{snapshot}/_status",
        "/_snapshot/{repository}/{snapshot}/{index}/_status",
    ] {
        assert_eq!(
            rule_of(false, Some(Method::Get), route),
            Rule::Cluster("cluster:admin/snapshot/status")
        );
    }
}

#[test]
fn snapshot_status_human_format_keeps_raw_values_and_adds_display_values() {
    let r = rig_with(roomy());
    seed(&r);
    let got = call(&r, "GET", "/_snapshot/backups/daily-1/_status?human=true");
    assert_eq!(got.status, 200, "{}", got.text());
    let value: Value = serde_json::from_str(&got.text()).expect("snapshot status JSON");
    let stats = &value["snapshots"][0]["stats"];
    assert_eq!(stats["total"]["size"], "150b");
    assert_eq!(stats["total"]["size_in_bytes"], 150);
    assert_eq!(stats["time"], "1s");
    assert_eq!(stats["time_in_millis"], 1000);
}

#[test]
fn snapshot_status_validates_consumed_options_before_refusing_unused_options() {
    let r = rig_with(roomy());
    let invalid = call(
        &r,
        "GET",
        "/_snapshot/backups/daily-1/_status?cluster_manager_timeout=bad&bogus=true",
    );
    assert_eq!(invalid.status, 400, "{}", invalid.text());
    assert!(
        invalid.text().contains("number_format_exception"),
        "{}",
        invalid.text()
    );
    let name = call(&r, "GET", "/_snapshot/backups/daily-1/_status?repo=unused");
    assert_eq!(name.status, 400, "{}", name.text());
    assert!(
        name.text().contains("unrecognized parameter: [repo]"),
        "{}",
        name.text()
    );
}

#[test]
fn snapshot_status_reads_a_legacy_name_until_its_register_releases_it() {
    use oss_blob::SliceSource;

    let r = rig_with(roomy());
    seed(&r);
    let legacy = oss_format::snapshot_legacy_key("", "backups", "daily-2").expect("legacy key");
    let bytes = super::fixture("snapshot-in-progress.json");
    r.store
        .put(&legacy, &mut SliceSource::new(&bytes), &mut [0; 256])
        .expect("legacy snapshot");
    let path = "/_snapshot/backups/daily-2/_status";
    let getting = r.store.meter().count(S3Op::Get);
    let listing = r.store.meter().count(S3Op::List);
    let got = call(&r, "GET", path);
    assert_eq!(got.status, 200, "{}", got.text());
    let view: Value = serde_json::from_str(&got.text()).expect("snapshot status JSON");
    assert_eq!(view["snapshots"][0]["state"], "STARTED");
    assert_eq!(r.store.meter().count(S3Op::Get) - getting, 3);
    assert_eq!(r.store.meter().count(S3Op::List), listing);

    let state = oss_format::snapshot_state_key("", "backups", "daily-2").expect("name register");
    r.store
        .create_register(&state, br#"{"_released":true}"#)
        .expect("release name");
    let getting = r.store.meter().count(S3Op::Get);
    let gone = call(&r, "GET", path);
    assert_eq!(gone.status, 404, "{}", gone.text());
    assert!(
        gone.text().contains("snapshot_missing_exception"),
        "{}",
        gone.text()
    );
    assert!(
        gone.text().contains("[backups:daily-2] is missing"),
        "{}",
        gone.text()
    );
    assert_eq!(r.store.meter().count(S3Op::Get) - getting, 2);
    assert_eq!(r.store.meter().count(S3Op::List), listing);
}

#[test]
fn snapshot_status_review_normalizes_singleton_all_and_stock_multiple_snapshot_errors() {
    let r = rig_with(roomy());
    seed(&r);
    let all = call(&r, "GET", "/_snapshot/backups/_status?snapshot=_all%2C");
    assert_eq!(
        (all.status, all.text().as_str()),
        (200, r#"{"snapshots":[]}"#)
    );
    let invalid = call(
        &r,
        "GET",
        "/_snapshot/backups/_status?snapshot=a%2Cb&index=logs",
    );
    assert_eq!(invalid.status, 400, "{}", invalid.text());
    assert!(
        invalid.text().contains("'snapshot' param = [[a, b]]"),
        "{}",
        invalid.text()
    );
    let empty_leading = call(
        &r,
        "GET",
        "/_snapshot/backups/_status?snapshot=%2Ca&index=logs",
    );
    assert_eq!(empty_leading.status, 400, "{}", empty_leading.text());
    assert!(
        empty_leading.text().contains("'snapshot' param = [[, a]]"),
        "{}",
        empty_leading.text()
    );
}

#[test]
fn snapshot_status_review_caps_the_header_of_a_record_without_indices() {
    use oss_blob::SliceSource;

    let r = rig_with(roomy());
    seed(&r);
    let key = oss_format::snapshot_legacy_key("", "backups", "wide-header").expect("legacy key");
    let record = serde_json::json!({
        "repo": "backups", "name": "wide-header", "uuid": "a".repeat(4 << 20),
        "shallow": true, "start_time_in_millis": 1, "end_time_in_millis": 2, "indices": {},
    })
    .to_string();
    r.store
        .put(
            &key,
            &mut SliceSource::new(record.as_bytes()),
            &mut [0; 4096],
        )
        .expect("legacy snapshot");
    let got = call(&r, "GET", "/_snapshot/backups/wide-header/_status");
    assert_eq!(got.status, 429);
    assert!(got.text().contains("circuit_breaking_exception"));
}

mod capture_errors;
