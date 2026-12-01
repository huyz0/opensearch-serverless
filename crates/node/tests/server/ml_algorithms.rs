//! docs/specs/ml-commons slice 6: `_train`, `_train_predict` and `_execute` for the classic
//! algorithms: a name stock does not know, the sample calculator, and the refusal by name.

use oss_node::ml_route::AgentLimits;
use serde_json::{Value, json};

use super::ml_agent_run::{call, ok, refused, rig_with};

fn post(path: &str, body: &Value) -> (u16, String) {
    let r = rig_with(1, AgentLimits::default(), false, None);
    let reply = call(&r, "POST", path, Some(body));
    (reply.status, reply.text())
}

#[test]
fn the_sample_calculator_sums_and_orders() {
    let r = rig_with(1, AgentLimits::default(), false, None);
    for (op, want) in [("sum", "6.0"), ("max", "3.0"), ("min", "1.0")] {
        let body = json!({"operation": op, "input_data": [1.0, 2.0, 3.0]});
        let reply = call(&r, "POST", "_execute/local_sample_calculator", Some(&body));
        assert_eq!(reply.text(), format!("{{\"result\":{want}}}"));
    }
    ok(&call(
        &r,
        "POST",
        "_execute/LOCAL_SAMPLE_CALCULATOR",
        Some(&json!({"operation": "sum", "input_data": []})),
    ));
}

#[test]
fn an_operation_the_calculator_lacks_is_stocks_answer() {
    let (status, text) = post(
        "_execute/local_sample_calculator",
        &json!({"operation": "nope", "input_data": [1.0]}),
    );
    assert_eq!(status, 400);
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        v,
        json!({"status": 400, "error": {"type": "IllegalArgumentException",
            "reason": "Invalid Request", "details": "can't support this operation"}})
    );
}

#[test]
fn a_name_stock_does_not_know_is_refused_on_every_route() {
    let r = rig_with(1, AgentLimits::default(), false, None);
    for path in ["_train/nope", "_train_predict/nope", "_execute/nope"] {
        refused(
            &call(&r, "POST", path, Some(&json!({"parameters": {}}))),
            400,
            "Wrong function name",
        );
    }
}

#[test]
fn a_classic_algorithm_is_refused_by_name() {
    let r = rig_with(1, AgentLimits::default(), false, None);
    for path in ["_train/kmeans", "_train_predict/kmeans", "_execute/kmeans"] {
        refused(
            &call(
                &r,
                "POST",
                path,
                Some(&json!({"parameters": {"centroids": 2}})),
            ),
            400,
            "The algorithm [kmeans] is not served by this node",
        );
    }
}

#[test]
fn the_calculator_needs_its_input() {
    let r = rig_with(1, AgentLimits::default(), false, None);
    let path = "_execute/local_sample_calculator";
    refused(
        &call(&r, "POST", path, Some(&json!({"input_data": [1]}))),
        400,
        "operation is required",
    );
    refused(
        &call(&r, "POST", path, Some(&json!({"operation": "sum"}))),
        400,
        "input_data is required",
    );
    refused(
        &call(
            &r,
            "POST",
            path,
            Some(&json!({"operation": "max", "input_data": []})),
        ),
        400,
        "input_data must not be empty",
    );
}
