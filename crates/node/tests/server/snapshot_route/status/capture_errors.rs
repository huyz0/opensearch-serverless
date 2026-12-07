//! Status projection of finished captures with missing or damaged shards.

use super::{BlobStore, S3Op, Value, call, rig_with, roomy, seed};

#[test]
fn snapshot_status_checks_only_the_requested_legacy_index_file_totals() {
    use oss_blob::SliceSource;
    use serde_json::json;

    let r = rig_with(roomy());
    seed(&r);
    let key = oss_format::snapshot_legacy_key("", "backups", "mixed").unwrap();
    let capture = json!({
        "repo": "backups", "name": "mixed", "uuid": "snapuuid00000000000003",
        "shallow": true, "start_time_in_millis": 1, "end_time_in_millis": 2,
        "indices": {
            "logs": {"uuid": "uuidlogs0000000000000A", "number_of_shards": 1,
                "shards": [{"shard": 0, "term": 1, "files": {"_0.cfs": "t=1/_0.seg#0:64"},
                    "lengths": {"_0.cfs": 64}}]},
            "metrics": {"uuid": "uuidmetrics00000000B", "number_of_shards": 1,
                "shards": [{"shard": 0, "term": 1, "files": {"_0.cfs": "t=1/_0.seg#0:64"},
                    "lengths": {"_0.cfs": -1}}]},
        },
    })
    .to_string();
    r.store
        .put(
            &key,
            &mut SliceSource::new(capture.as_bytes()),
            &mut [0; 4096],
        )
        .expect("legacy capture");

    let listed = r.store.meter().count(S3Op::List);
    let selected = call(&r, "GET", "/_snapshot/backups/mixed/logs/_status");
    assert_eq!(selected.status, 200, "{}", selected.text());
    let good: Value = serde_json::from_str(&selected.text()).unwrap();
    assert_eq!(
        good["snapshots"][0]["stats"]["total"],
        json!({"file_count": 1, "size_in_bytes": 64})
    );
    assert_eq!(
        good["snapshots"][0]["indices"].as_object().unwrap().len(),
        1
    );

    for path in [
        "/_snapshot/backups/mixed/metrics/_status",
        "/_snapshot/backups/daily-1,mixed/_status",
    ] {
        let response = call(&r, "GET", path);
        assert_eq!(response.status, 500, "{}", response.text());
        let body: Value = serde_json::from_str(&response.text()).unwrap();
        assert_eq!(body["error"]["type"], "snapshot_unreadable", "{body}");
        assert!(
            body["error"]["reason"]
                .as_str()
                .unwrap()
                .contains("non-negative"),
            "{body}"
        );
        assert!(body.get("snapshots").is_none());
    }
    assert_eq!(r.store.meter().count(S3Op::List), listed);
}

#[test]
fn snapshot_status_distinguishes_partial_and_failed_captures() {
    use oss_format::{IndexCapture, ShardCapture, SnapshotDraft};
    use oss_meta::SnapshotTaker;
    use serde_json::json;

    let r = rig_with(roomy());
    seed(&r);
    let taker = SnapshotTaker::new(r.store.clone(), "");
    for (name, uuid, failed_shards, captured, expected) in [
        (
            "partial",
            "snapuuid00000000000003",
            vec![1],
            true,
            "PARTIAL",
        ),
        (
            "failed",
            "snapuuid00000000000004",
            vec![0, 1],
            false,
            "FAILED",
        ),
    ] {
        let shards = if captured {
            vec![ShardCapture {
                shard: 0,
                term: 1,
                files: [("_0.cfs".into(), "t=1/_0.seg#0:64".into())].into(),
                lengths: [("_0.cfs".into(), 64)].into(),
            }]
        } else {
            Vec::new()
        };
        let record = SnapshotDraft {
            repo: "backups".into(),
            name: name.into(),
            uuid: uuid.into(),
            storage_generation: Some(uuid.into()),
            shallow: true,
            start_millis: 100,
            end_millis: 200,
            global_state: None,
            indices: vec![IndexCapture {
                name: "logs".into(),
                uuid: "uuidlogs0000000000000A".into(),
                number_of_shards: 2,
                mapping: None,
                settings: None,
                shards,
                failed_shards,
                aliases: Vec::new(),
                aliases_truncated: false,
            }],
        };
        let mut scratch = [0; 4096];
        let reservation = taker.reserve(&record, &mut scratch).expect("reserve name");
        taker
            .publish_marker(&reservation, &record, &mut scratch)
            .expect("publish marker");
        taker
            .finish(&reservation, &record, &mut scratch)
            .expect("finish capture");
        let response = call(&r, "GET", &format!("/_snapshot/backups/{name}/_status"));
        assert_eq!(response.status, 200, "{}", response.text());
        let body: Value = serde_json::from_str(&response.text()).unwrap();
        let snapshot = &body["snapshots"][0];
        assert_eq!(snapshot["state"], expected, "{snapshot}");
        let done = u32::from(captured);
        assert_eq!(
            snapshot["shards_stats"],
            json!({
                "initializing": 0, "started": 0, "finalizing": 0,
                "done": done, "failed": 2 - done, "total": 2,
            })
        );
        assert_eq!(
            snapshot["stats"]["total"],
            json!({"file_count": done, "size_in_bytes": 64 * done})
        );
        let shards = &snapshot["indices"]["logs"]["shards"];
        assert_eq!(
            shards["0"]["stage"],
            if captured { "DONE" } else { "FAILURE" }
        );
        assert_eq!(shards["1"]["stage"], "FAILURE");
    }
}

#[test]
fn snapshot_status_reports_combined_selector_validation_and_numeric_time_errors() {
    use serde_json::json;

    let r = rig_with(roomy());
    let meter = r.store.meter();
    let before = S3Op::ALL.map(|op| meter.count(op));
    let combined = call(&r, "GET", "/_snapshot/_status?snapshot=a,b&index=logs");
    assert_eq!(combined.status, 400, "{}", combined.text());
    let combined: Value = serde_json::from_str(&combined.text()).unwrap();
    assert_eq!(
        combined["error"]["type"],
        "action_request_validation_exception"
    );
    assert_eq!(
        combined["error"]["reason"],
        concat!(
            "Validation Failed: 1: index list filter is supported only when a single ",
            "'repository' is passed, but found 'repository' param = [_all];",
            "2: index list filter is supported only when a single 'snapshot' is passed, ",
            "but found 'snapshot' param = [[a, b]];",
        )
    );

    let timeout = call(&r, "GET", "/_snapshot/_status?master_timeout=nopems");
    assert_eq!(timeout.status, 400, "{}", timeout.text());
    let timeout: Value = serde_json::from_str(&timeout.text()).unwrap();
    assert_eq!(timeout["error"]["type"], "illegal_argument_exception");
    assert_eq!(timeout["error"]["reason"], "failed to parse [nopems]");
    assert_eq!(
        timeout["error"]["caused_by"],
        json!({"type":"number_format_exception","reason":"For input string: \"nope\""})
    );
    for selector in ["%20", "bad%2Frepo"] {
        let empty = call(
            &r,
            "GET",
            &format!("/_snapshot/_status?repository={selector}"),
        );
        assert_eq!(
            (empty.status, empty.text().as_str()),
            (200, r#"{"snapshots":[]}"#)
        );
    }
    assert_eq!(S3Op::ALL.map(|op| meter.count(op)), before);
}

#[test]
fn snapshot_status_refuses_an_oversized_shard_projection() {
    use oss_blob::SliceSource;

    let r = rig_with(roomy());
    seed(&r);
    let key = oss_format::snapshot_legacy_key("", "backups", "too-wide").unwrap();
    let record = br#"{"repo":"backups","name":"too-wide","uuid":"snapuuid00000000000004","shallow":true,"start_time_in_millis":1,"end_time_in_millis":2,"indices":{"logs":{"uuid":"uuidlogs0000000000000A","number_of_shards":4097,"shards":[]}}}"#;
    r.store
        .put(&key, &mut SliceSource::new(record), &mut [0; 4096])
        .expect("legacy snapshot");
    let listed = r.store.meter().count(S3Op::List);
    let reply = call(&r, "GET", "/_snapshot/backups/too-wide/_status");
    assert_eq!(reply.status, 429, "{}", reply.text());
    let value: Value = serde_json::from_str(&reply.text()).unwrap();
    assert_eq!(value["error"]["type"], "circuit_breaking_exception");
    assert!(value.get("snapshots").is_none());
    assert_eq!(r.store.meter().count(S3Op::List), listed);
}

#[test]
fn snapshot_status_caps_running_markers_before_fetching_any_capture() {
    use oss_blob::SliceSource;
    use oss_meta::MAX_SNAPSHOT_STATUS_CANDIDATES;

    let r = rig_with(roomy());
    for number in 0..=MAX_SNAPSHOT_STATUS_CANDIDATES {
        let key = oss_format::snapshot_legacy_key("", "backups", &format!("pending-{number:04}"))
            .expect("inventory marker");
        r.store
            .put(&key, &mut SliceSource::new(b"marker"), &mut [0; 32])
            .expect("published marker");
    }
    let meter = r.store.meter();
    let gets = meter.count(S3Op::Get);
    let lists = meter.count(S3Op::List);
    for path in ["/_snapshot/_status", "/_snapshot/backups/_status"] {
        let response = call(&r, "GET", path);
        assert_eq!(response.status, 429, "{}", response.text());
        let error: Value = serde_json::from_str(&response.text()).unwrap();
        assert_eq!(error["error"]["type"], "circuit_breaking_exception");
        assert_eq!(
            error["error"]["reason"],
            format!(
                "snapshot status exceeds the scan limit of {MAX_SNAPSHOT_STATUS_CANDIDATES} published markers; select a snapshot"
            )
        );
        assert!(error.get("snapshots").is_none());
    }
    assert_eq!(meter.count(S3Op::Get), gets);
    assert_eq!(meter.count(S3Op::List) - lists, 2);
}

#[test]
fn snapshot_status_validates_an_index_filter_on_an_unselected_snapshot() {
    let r = rig_with(roomy());
    let meter = r.store.meter();
    let before = S3Op::ALL.map(|op| meter.count(op));
    for (path, status, kind, reason) in [
        (
            "/_snapshot/_status?repository=backups&index=logs",
            400,
            "action_request_validation_exception",
            "Validation Failed: 1: index list filter is supported only when a single 'snapshot' is passed, but found 'snapshot' param = [_all];",
        ),
        (
            "/_snapshot/_status?repository=bad%2Frepo&snapshot=daily-1",
            404,
            "repository_missing_exception",
            "[bad/repo] missing",
        ),
        (
            "/_snapshot/_status?repository=backups&snapshot=daily-1&human=maybe",
            400,
            "illegal_argument_exception",
            "Failed to parse value [maybe] as only [true] or [false] are allowed.",
        ),
    ] {
        let response = call(&r, "GET", path);
        assert_eq!(response.status, status, "{}", response.text());
        let error: Value = serde_json::from_str(&response.text()).unwrap();
        assert_eq!(error["error"]["type"], kind);
        assert_eq!(error["error"]["reason"], reason);
    }
    assert_eq!(S3Op::ALL.map(|op| meter.count(op)), before);
}

#[test]
fn snapshot_status_filters_duplicate_and_invalid_names_before_reading_captures() {
    use oss_blob::SliceSource;

    let r = rig_with(roomy());
    seed(&r);
    let key = oss_format::snapshot_legacy_key("", "backups", "daily-2").unwrap();
    let record = br#"{"repo":"backups","name":"daily-2","uuid":"snapuuid00000000000004","shallow":true,"start_time_in_millis":1,"end_time_in_millis":2,"indices":{}}"#;
    r.store
        .put(&key, &mut SliceSource::new(record), &mut [0; 256])
        .expect("second capture");
    let meter = r.store.meter();
    let gets = meter.count(S3Op::Get);
    let lists = meter.count(S3Op::List);
    let response = call(
        &r,
        "GET",
        "/_snapshot/backups/_status?snapshot=daily-1,daily-1,bad%2Fname,daily-2&ignore_unavailable=true",
    );
    assert_eq!(response.status, 200, "{}", response.text());
    let response: Value = serde_json::from_str(&response.text()).unwrap();
    let snapshots = response["snapshots"].as_array().unwrap();
    assert_eq!(snapshots.len(), 2);
    assert_eq!(snapshots[0]["snapshot"], "daily-1");
    assert_eq!(snapshots[1]["snapshot"], "daily-2");
    assert_eq!(meter.count(S3Op::Get) - gets, 4);
    assert_eq!(meter.count(S3Op::List), lists);
}

#[test]
fn snapshot_status_rejects_conflicting_timeouts_and_too_many_selectors_before_access() {
    let r = rig_with(roomy());
    let meter = r.store.meter();
    let before = S3Op::ALL.map(|op| meter.count(op));
    let large = format!(
        "/_snapshot/_status?snapshot={}",
        std::iter::repeat_n("one", 257)
            .collect::<Vec<_>>()
            .join(",")
    );
    for (path, kind, reason) in [
        (
            "/_snapshot/_status?master_timeout=1s&cluster_manager_timeout=2s",
            "parse_exception",
            "Please only use one of the request parameters [master_timeout, cluster_manager_timeout].",
        ),
        (
            large.as_str(),
            "illegal_argument_exception",
            "too many snapshot status selectors",
        ),
    ] {
        let response = call(&r, "GET", path);
        assert_eq!(response.status, 400, "{}", response.text());
        let error: Value = serde_json::from_str(&response.text()).unwrap();
        assert_eq!(error["error"]["type"], kind);
        assert_eq!(error["error"]["reason"], reason);
    }
    assert_eq!(S3Op::ALL.map(|op| meter.count(op)), before);
}
