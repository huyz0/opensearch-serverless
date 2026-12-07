//! docs/specs/ad-stats: the plugin's stats routes, shaped as the stock
//! 3.10.0 recording (`fixtures/stock-plugins/ad.json`, steps 47 to 50 and 84).

use crate::ad_routes::{ROOT, call, create, detector, json_of, rig_with, total};

use oss_blob::S3Op;
use serde_json::json;

// AC-1
#[test]
fn the_stats_count_detectors_by_kind_and_name_only_known_stats() {
    let r = rig_with(None);
    let empty = json_of(&call(&r, "GET", &format!("{ROOT}/stats"), None));
    assert_eq!(empty["detector_count"], 0, "{empty}");
    assert_eq!(empty["anomaly_detectors_index_status"], "non-existent");
    let mut hc = detector();
    hc["name"] = json!("hc");
    hc["category_field"] = json!(["host"]);
    create(&r, &detector());
    create(&r, &hc);
    let full = json_of(&call(&r, "GET", &format!("{ROOT}/stats"), None));
    assert_eq!(full["detector_count"], 2, "{full}");
    assert_eq!(full["hc_detector_count"], 1);
    assert_eq!(full["single_stream_detector_count"], 1);
    assert_eq!(full["anomaly_detectors_index_status"], "green");
    assert!(full["nodes"]["local"]["ad_execute_request_count"].is_number());
    for path in ["/_local/stats", "/stats"] {
        let again = call(&r, "GET", &format!("{ROOT}{path}"), None);
        assert_eq!(again.status, 200, "{}", again.text());
    }
    let named = json_of(&call(
        &r,
        "GET",
        &format!("{ROOT}/stats/anomaly_detectors_index_status,detector_count"),
        None,
    ));
    assert_eq!(named["detector_count"], 2);
    assert_eq!(named["nodes"]["local"], json!({}), "{named}");
    let legacy = call(
        &r,
        "GET",
        "/_opendistro/_anomaly_detection/stats/detector_count",
        None,
    );
    assert_eq!(legacy.status, 200);
    let unknown = call(&r, "GET", &format!("{ROOT}/stats/nope"), None);
    assert_eq!(unknown.status, 400);
    assert!(
        unknown
            .text()
            .contains("contains unrecognized stat: [nope]")
    );
}

// AC-2
#[test]
fn the_kinds_are_read_once_and_a_count_alone_reads_no_body() {
    let r = rig_with(None);
    create(&r, &detector());
    let before = total(&r, S3Op::Get);
    let _ = call(&r, "GET", &format!("{ROOT}/stats/detector_count"), None);
    let one_read = total(&r, S3Op::Get).saturating_sub(before);
    let before = total(&r, S3Op::Get);
    let _ = call(&r, "GET", &format!("{ROOT}/stats"), None);
    let first = total(&r, S3Op::Get).saturating_sub(before);
    let before = total(&r, S3Op::Get);
    let _ = call(&r, "GET", &format!("{ROOT}/stats"), None);
    let second = total(&r, S3Op::Get).saturating_sub(before);
    assert!(first > one_read, "the first full stats reads the bodies");
    assert_eq!(second, one_read, "the second reuses the kinds it read");
}
