//! docs/specs/alerting-cluster-health: a `CLUSTER_HEALTH` input reads the
//! node's cluster health, and nothing else of the cluster-metrics inputs.

use crate::alerting_routes::{BASE, call, monitor, rig_service};

use std::sync::Arc;

use oss_node::alerting_route::ClusterHealth;
use serde_json::{Value, json};

fn health_monitor(params: &str, api: &str) -> Value {
    let mut body = monitor("health", false);
    body["inputs"] = json!([{"uri": {
        "api_type": api, "path": "_cluster/health/", "path_params": params,
        "url": "http://localhost:9200/_cluster/health/"}}]);
    body
}

// docs/specs/alerting-cluster-health AC-1, AC-2
#[test]
fn a_cluster_health_input_runs_and_hands_the_health_to_the_trigger() {
    let slot = Arc::new(ClusterHealth::new());
    let _ = slot.set(Box::new(|| {
        Some(json!({"status": "green", "number_of_nodes": 3}))
    }));
    let r = rig_service(|s| s.with_cluster_health(Arc::clone(&slot)));
    let (status, made) = call(
        &r,
        "POST",
        BASE,
        Some(&health_monitor("", "CLUSTER_HEALTH")),
    );
    assert_eq!(status, 201, "{made}");
    let (status, ran) = call(
        &r,
        "POST",
        &format!("{BASE}/_execute?dryrun=true"),
        Some(&health_monitor("", "CLUSTER_HEALTH")),
    );
    assert_eq!(status, 200, "{ran}");
    assert_eq!(
        ran["input_results"]["results"][0]["status"], "green",
        "{ran}"
    );
    assert_eq!(ran["input_results"]["results"][0]["number_of_nodes"], 3);
}

// docs/specs/alerting-cluster-health AC-3
#[test]
fn other_cluster_metrics_and_an_index_path_stay_refused() {
    let slot = Arc::new(ClusterHealth::new());
    let _ = slot.set(Box::new(|| Some(json!({"status": "green"}))));
    let r = rig_service(|s| s.with_cluster_health(Arc::clone(&slot)));
    for (params, api) in [("my-index", "CLUSTER_HEALTH"), ("", "NODES_STATS")] {
        let (status, answer) = call(&r, "POST", BASE, Some(&health_monitor(params, api)));
        assert_eq!(status, 501, "{api} {params}: {answer}");
    }
}

// docs/specs/alerting-cluster-health AC-3
#[test]
fn only_a_query_level_monitor_takes_the_input_and_a_path_parameter_must_be_text() {
    let slot = Arc::new(ClusterHealth::new());
    let _ = slot.set(Box::new(|| Some(json!({"status": "green"}))));
    let r = rig_service(|s| s.with_cluster_health(Arc::clone(&slot)));
    let mut bucket = health_monitor("", "CLUSTER_HEALTH");
    bucket["monitor_type"] = json!("bucket_level_monitor");
    let (status, answer) = call(&r, "POST", BASE, Some(&bucket));
    assert_eq!(status, 501, "{answer}");
    let mut odd = health_monitor("", "CLUSTER_HEALTH");
    odd["inputs"][0]["uri"]["path_params"] = json!(["idx"]);
    let (status, answer) = call(&r, "POST", BASE, Some(&odd));
    assert_eq!(status, 501, "{answer}");
    let (status, answer) = call(
        &r,
        "POST",
        BASE,
        Some(&health_monitor("  ", "CLUSTER_HEALTH")),
    );
    assert_eq!(status, 201, "{answer}");
}

// docs/specs/alerting-cluster-health AC-5
#[test]
fn a_source_that_cannot_answer_is_a_503_not_a_refusal() {
    let slot = Arc::new(ClusterHealth::new());
    let _ = slot.set(Box::new(|| None));
    let r = rig_service(|s| s.with_cluster_health(Arc::clone(&slot)));
    let (status, ran) = call(
        &r,
        "POST",
        &format!("{BASE}/_execute"),
        Some(&health_monitor("", "CLUSTER_HEALTH")),
    );
    assert_eq!(status, 503, "{ran}");
}

// docs/specs/alerting-cluster-health AC-4
#[test]
fn a_node_without_a_health_source_refuses_the_input_when_it_runs() {
    let r = rig_service(|s| s);
    let (status, ran) = call(
        &r,
        "POST",
        &format!("{BASE}/_execute"),
        Some(&health_monitor("", "CLUSTER_HEALTH")),
    );
    assert_eq!(status, 501, "{ran}");
}
