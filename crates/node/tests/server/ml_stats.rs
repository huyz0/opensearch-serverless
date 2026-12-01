//! docs/specs/ml-commons slice 4: this node's predict counters and the counts `stats` reads.

use std::time::Duration;

use oss_blob::S3Op;
use oss_node::ml_route::Limits;
use serde_json::json;

use super::ml_predict::{Fixture, Seen, call, model, ok, predict, refused, rig, total};

// AC-14
#[test]
fn profile_and_stats_count_this_nodes_predicts_and_failures_and_never_list() {
    let fx = Fixture::start(Box::new(|s: &Seen| {
        if s.body.contains("boom") {
            (500, "boom".to_owned())
        } else {
            (200, r#"{"ok":1}"#.to_owned())
        }
    }));
    let r = rig(fx.port, Limits::default(), Duration::from_secs(60), true);
    let m = model(&r, fx.port);
    ok(&call(&r, "POST", &format!("models/{m}/_deploy"), None));
    for _ in 0..3 {
        ok(&predict(&r, &m, json!({"input": "hi"})));
    }
    for _ in 0..2 {
        assert_eq!(predict(&r, &m, json!({"input": "boom"})).status, 500);
    }
    let one = ok(&call(&r, "GET", &format!("profile/models/{m}"), None));
    let model_profile = &one["nodes"]["node"]["models"][&m];
    assert_eq!(model_profile["model_state"], "DEPLOYED", "{one}");
    assert_eq!(model_profile["worker_nodes"], json!(["node"]));
    assert_eq!(model_profile["predict_request_stats"]["count"], 5, "{one}");
    assert_eq!(model_profile["model_inference_stats"]["count"], 3, "{one}");
    for k in ["max", "min", "average", "p50", "p90", "p99"] {
        assert!(model_profile["predict_request_stats"][k].is_number(), "{k}");
    }
    let all = ok(&call(&r, "GET", "profile/models", None));
    assert_eq!(all["nodes"]["node"]["models"][&m], *model_profile, "{all}");
    let tasks = ok(&call(&r, "GET", "profile/tasks", None));
    assert_eq!(tasks, json!({"nodes": {"node": {"tasks": {}}}}));
    let stats = ok(&call(
        &r,
        "GET",
        "stats/ml_connector_count,ml_model_count",
        None,
    ));
    assert_eq!(stats, json!({"ml_connector_count": 1, "ml_model_count": 1}));
    refused(
        &call(&r, "GET", "stats/nope", None),
        400,
        "Wrong ML cluster level stat",
    );
    assert_eq!(total(&r, S3Op::List), 0);
}
