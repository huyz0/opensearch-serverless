//! docs/specs/knn-plugin-api AC-38: radial, filtered and option searches over a
//! model-mapped field answer as the stock 3.10.0 recording
//! (fixtures/stock-plugins/knn-model-radial.json) does.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::support;

use std::time::{Duration, Instant};

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;
use serde_json::Value;

const RECORDING: &str = include_str!("../../../../fixtures/stock-plugins/knn-model-radial.json");

fn boot(root: &std::path::Path) -> Node {
    let root = root.display().to_string();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                "OSS_KNN" => "true",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

fn call(node: &Node, method: &str, target: &str, body: Option<&str>) -> support::Reply {
    support::request(node.addr(), method, target, body.map(str::as_bytes))
}

/// The hits of a search answer as (id, score) pairs, and its total.
fn hits(body: &Value) -> (Vec<(String, f64)>, Value) {
    let h = &body["hits"];
    let list = h["hits"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|x| {
                    (
                        x["_id"].as_str().unwrap_or("").to_owned(),
                        x["_score"].as_f64().unwrap_or(f64::NAN),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    (list, h["total"].clone())
}

fn first_reason(body: &Value) -> String {
    body["error"]["root_cause"][0]["reason"]
        .as_str()
        .unwrap_or("")
        .to_owned()
}

// AC-38
#[test]
fn radial_filtered_and_option_searches_over_a_model_field_answer_as_stock_does() {
    let rec: Value = serde_json::from_str(RECORDING).expect("recording");
    let steps = rec["steps"].as_array().expect("steps");
    let dir = TempDir::new("boot-knn-model-radial");
    let node = boot(dir.path());
    // The training index holds the recording's 40 vectors; every cluster is probed, so the
    // answers do not depend on where the clusters fall.
    let plain = r#"{"mappings":{"properties":{"v":{"type":"knn_vector","dimension":3,"method":{"name":"hnsw","engine":"lucene","space_type":"l2"}}}}}"#;
    assert_eq!(
        call(&node, "PUT", "/compat-radtrain", Some(plain)).status,
        200
    );
    let load = steps
        .iter()
        .find(|s| s["request"]["raw"].is_string())
        .expect("a bulk step");
    let raw = load["request"]["raw"].as_str().unwrap();
    let r = call(
        &node,
        "POST",
        "/compat-radtrain/_bulk?refresh=true",
        Some(raw),
    );
    assert_eq!(r.status, 200, "{}", r.text());

    let mut mismatches = Vec::new();
    for step in steps {
        let name = step["name"].as_str().unwrap_or("");
        let req = &step["request"];
        let method = req["method"].as_str().unwrap();
        let mut path = req["path"].as_str().unwrap().to_owned();
        if let Some(q) = req["query"].as_object() {
            let pairs: Vec<String> = q
                .iter()
                .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or("")))
                .collect();
            path = format!("{path}?{}", pairs.join("&"));
        }
        let body = match (req.get("raw").and_then(Value::as_str), req.get("body")) {
            (Some(raw), _) => Some(raw.to_owned()),
            (None, Some(b)) => Some(b.to_string()),
            _ => None,
        };
        let reply = call(&node, method, &path, body.as_deref());
        if method == "GET" && path.contains("/models/") {
            let until = Instant::now() + Duration::from_secs(60);
            let mut text = reply.text();
            while !text.contains("\"state\":\"created\"") && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(100));
                text = call(&node, method, &path, None).text();
            }
            continue;
        }
        if !path.contains("/_search") {
            if reply.status != 200 {
                mismatches.push(format!("{name}: status {} {}", reply.status, reply.text()));
            }
            continue;
        }
        let want = &step["response"];
        let want_status = want["status"].as_u64().unwrap();
        if u64::from(reply.status) != want_status {
            mismatches.push(format!(
                "{name}: status {} want {want_status}: {}",
                reply.status,
                reply.text()
            ));
            continue;
        }
        let got: Value = serde_json::from_str(&reply.text()).expect("json");
        if want_status == 200 {
            let (g, gt) = hits(&got);
            let (w, wt) = hits(&want["body"]);
            let same = g.len() == w.len()
                && g.iter()
                    .zip(&w)
                    .all(|(a, b)| a.0 == b.0 && (a.1 - b.1).abs() < 1e-4);
            if !same || gt != wt {
                mismatches.push(format!("{name}: got {g:?} {gt} want {w:?} {wt}"));
            }
        } else if first_reason(&got) != first_reason(&want["body"]) {
            mismatches.push(format!(
                "{name}: reason {:?} want {:?}",
                first_reason(&got),
                first_reason(&want["body"])
            ));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}
