//! What lets a serverless create past Java's probe, and what keeps a create
//! from being judged by a refusal that is not the probe key's alone.

use std::sync::Arc;

use serde_json::{Value, json};

use super::super::health::compute::tests::recorded;
use super::super::upstreams::Known;
use super::tests::{HYBRID, Kept, body, member, put};

#[test]
fn only_javas_refusal_of_the_probe_key_alone_passes() {
    use super::super::tests::PROBE_REFUSED;
    assert!(super::authorized(400, PROBE_REFUSED.as_bytes()));
    assert!(!super::authorized(403, PROBE_REFUSED.as_bytes()));
    let mut other: Value = serde_json::from_str(PROBE_REFUSED).expect("json");
    other["error"]["suppressed"] = json!([{"type": "illegal_argument_exception"}]);
    assert!(!super::authorized(400, &body(&other)));
    for (key, value) in [
        (
            "reason",
            json!("unknown setting [index.sort.x] please check"),
        ),
        ("type", json!("illegal_argument_exception")),
    ] {
        let mut other: Value = serde_json::from_str(PROBE_REFUSED).expect("json");
        other["error"][key] = value;
        assert!(!super::authorized(400, &body(&other)), "{key}");
    }
    let mut two: Value = serde_json::from_str(PROBE_REFUSED).expect("json");
    let cause = two["error"]["root_cause"][0].clone();
    two["error"]["root_cause"] = json!([cause.clone(), cause]);
    assert!(!super::authorized(400, &body(&two)));
    assert!(!super::authorized(400, b"Bad Request"));
    // Java suggests a near key: still the probe key alone.
    let near = PROBE_REFUSED.replace(
        "please check that any required plugins are installed, or check the breaking changes documentation for removed settings",
        "did you mean [index.x]?",
    );
    assert!(super::authorized(400, near.as_bytes()));
}

/// Java's summary with `http.detailed_errors.enabled: false`, as the
/// manager gives it for the probe key.
const SUMMARY: &str = r#"{"error":"SettingsException[unknown setting [index.~serverless.authorize_only] please check that any required plugins are installed, or check the breaking changes documentation for removed settings]","status":400}"#;

#[test]
fn a_summary_passes_only_as_the_managers_refusal_of_the_probe_key() {
    assert!(super::authorized(400, SUMMARY.as_bytes()));
    assert!(!super::authorized(403, SUMMARY.as_bytes()));
    let others = [
        // Another node sums up the transport hop, not the refusal.
        SUMMARY.replace("SettingsException[", "RemoteTransportException[[m][127.0.0.1:9300][indices:admin/create]]; nested: SettingsException["),
        SUMMARY.replace("index.~serverless.authorize_only", "index.sort.x"),
        SUMMARY.replace("SettingsException", "IllegalArgumentException"),
        SUMMARY.replace("\"status\":400", "\"status\":403"),
        r#"{"error":"Unauthorized","status":400}"#.to_owned(),
        r#"{"error":7,"status":400}"#.to_owned(),
    ];
    for other in &others {
        assert!(!super::authorized(400, other.as_bytes()), "{other}");
    }
}

#[test]
fn a_key_java_would_judge_after_the_probe_key_is_refused_and_writes_nothing() {
    let records = Arc::new(Kept::default());
    let rig = member(Some(Arc::clone(&records)));
    let probes = || rig.forwarded.2.lock().expect("probes").len();
    for key in [
        "zz*",
        "~x",
        "index.~z",
        "index.~serverless.authorize_only",
        "index.\u{e9}t\u{e9}",
    ] {
        let sent = json!({"settings": {"index.serverless.storage.mode": "hybrid", key: "1"}});
        let (status, text) = put(&rig, "/fresh-1", &body(&sent));
        assert_eq!(status, 400, "{key}: {text}");
        assert!(text.contains("which Java must judge last"), "{key}: {text}");
    }
    // Keys sorting before it go to Java, whatever their value.
    for key in ["number_of_replicas", "a*", "archived.x", "index.zz"] {
        let sent = json!({"settings": {"index.serverless.storage.mode": "hybrid", key: "1"}});
        let (status, text) = put(&rig, "/fresh-1", &body(&sent));
        assert_eq!(status, 200, "{key}: {text}");
    }
    // Refused before any request: a probe for each key that went to Java only.
    assert_eq!(probes(), 4);
    assert_eq!(records.written.lock().expect("records").len(), 4);
}

#[test]
fn the_probe_goes_to_the_elected_manager_first() {
    let manager = recorded(16).nodes.cluster_manager.expect("a manager");
    let rig = member(Some(Arc::new(Kept::default())));
    let bases = vec![
        "http://127.0.0.1:1".to_owned(),
        "http://127.0.0.1:2".to_owned(),
    ];
    rig.upstreams.set(Known {
        bases: bases.clone(),
        max_body: 100 << 20,
        checked: true,
        by_node: [(manager, bases[1].clone())].into(),
        ..Known::default()
    });
    assert_eq!(put(&rig, "/fresh-1", HYBRID.as_bytes()).0, 200);
    // A manager serving no HTTP known here: no node preferred.
    rig.upstreams.set(Known {
        bases,
        max_body: 100 << 20,
        checked: true,
        ..Known::default()
    });
    assert_eq!(put(&rig, "/fresh-2", HYBRID.as_bytes()).0, 200);
    let firsts = rig.forwarded.4.lock().expect("firsts").clone();
    assert_eq!(firsts, [Some("http://127.0.0.1:2".to_owned()), None]);
}
