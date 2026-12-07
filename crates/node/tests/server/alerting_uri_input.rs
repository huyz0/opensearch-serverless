//! docs/specs/alerting-uri-input: a cluster-metrics (uri) input is refused,
//! at put and when a monitor stored earlier runs.

use crate::alerting_routes::{BASE, call, monitor, named, rig};

use std::sync::Arc;

use oss_blob::BlobStore;
use serde_json::{Value, json};

// docs/specs/alerting-uri-input AC-1, AC-2
#[test]
fn a_cluster_metrics_input_is_refused_at_create_update_and_execute() {
    let r = rig();
    let id = named(&r, "uri", false);
    let mut body = monitor("uri-input", false);
    body["inputs"] = json!([{"uri": {
        "api_type": "CLUSTER_HEALTH", "path": "_cluster/health",
        "path_params": "", "url": "http://localhost:9200/_cluster/health"}}]);
    let refused = |what: &str, status: u16, answer: &Value| {
        assert_eq!(status, 501, "{what}: {answer}");
        assert!(
            answer["error"]["reason"]
                .as_str()
                .is_some_and(|m| m.contains("cluster metrics input")),
            "{what}: {answer}"
        );
    };
    let (status, made) = call(&r, "POST", BASE, Some(&body));
    refused("create", status, &made);
    let blobs = Arc::clone(&r.store) as Arc<dyn BlobStore>;
    let monitors = oss_meta::Monitors::new(&blobs, "", "_default_").unwrap();
    assert_eq!(monitors.index().unwrap().len(), 1, "only the first monitor");
    let (status, put) = call(&r, "PUT", &format!("{BASE}/{id}"), Some(&body));
    refused("update", status, &put);
    let (_, kept) = call(&r, "GET", &format!("{BASE}/{id}"), None);
    assert_eq!(kept["monitor"]["name"], "uri");
    assert!(kept["monitor"]["inputs"][0]["search"].is_object(), "{kept}");
    let (status, ran) = call(&r, "POST", &format!("{BASE}/_execute"), Some(&body));
    refused("execute", status, &ran);
    // a uri beside a search is refused too, wherever it sits
    let mut second = monitor("uri-second", false);
    second["inputs"] = json!([monitor("x", false)["inputs"][0].clone(), {"uri": {}}]);
    let (status, answer) = call(&r, "POST", BASE, Some(&second));
    refused("second input", status, &answer);
}

// docs/specs/alerting-uri-input AC-3
#[test]
fn a_stored_cluster_metrics_monitor_is_refused_when_it_runs() {
    let r = rig();
    let mut stored = monitor("old-uri", false);
    stored["inputs"] = json!([{"uri": {"api_type": "CLUSTER_HEALTH"}}]);
    let blobs = Arc::clone(&r.store) as Arc<dyn BlobStore>;
    let monitors = oss_meta::Monitors::new(&blobs, "", "_default_").unwrap();
    let put = monitors
        .put(
            "old",
            stored.to_string().as_bytes(),
            false,
            "",
            1_234_567,
            oss_meta::PutGuard::Any,
        )
        .unwrap();
    assert!(matches!(put, oss_meta::PutOutcome::Stored(_)));
    let (status, ran) = call(&r, "POST", &format!("{BASE}/old/_execute"), None);
    assert_eq!(status, 501, "{ran}");
    assert!(ran.to_string().contains("cluster metrics input"), "{ran}");
}
