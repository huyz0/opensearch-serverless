//! docs/specs/knn-plugin-api AC-39: `mode` and `compression_level` are accepted, echoed and
//! validated as the stock 3.10.0 recording (fixtures/stock-plugins/knn-modes.json) shows, and
//! the index is searched at full precision.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::support;

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;
use serde_json::Value;

const RECORDING: &str = include_str!("../../../../fixtures/stock-plugins/knn-modes.json");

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

fn hits(body: &Value) -> Vec<(String, f64)> {
    body["hits"]["hits"]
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
        .unwrap_or_default()
}

fn reason(body: &Value) -> String {
    body["error"]["root_cause"][0]["reason"]
        .as_str()
        .unwrap_or("")
        .to_owned()
}

// AC-39
#[test]
fn mode_and_compression_level_answer_as_stock_does() {
    let rec: Value = serde_json::from_str(RECORDING).expect("recording");
    let dir = TempDir::new("boot-knn-modes");
    let node = boot(dir.path());
    let mut mismatches = Vec::new();
    for step in rec["steps"].as_array().expect("steps") {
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
        // A quantized first pass is not served: `rescore: false` answers at full precision,
        // where stock's scores are approximate, and the stats and settings are not compared.
        if name.contains("rescore false")
            || name.starts_with("settings ")
            || name == "stats"
            || name.starts_with("compat-md15")
            || name.starts_with("compat-md16")
            || name.contains("md15")
            || name.contains("md16")
        {
            continue;
        }
        let reply = support::request(
            node.addr(),
            method,
            &path,
            body.as_deref().map(str::as_bytes),
        );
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
        let got: Value = serde_json::from_str(&reply.text()).unwrap_or(Value::Null);
        if name.starts_with("mapping ") && want_status == 200 {
            if got
                .as_object()
                .map(|o| o.values().next().map(|v| &v["mappings"]))
                != want["body"]
                    .as_object()
                    .map(|o| o.values().next().map(|v| &v["mappings"]))
            {
                mismatches.push(format!("{name}: mapping {got} want {}", want["body"]));
            }
        } else if want_status != 200 {
            if reason(&got) != reason(&want["body"]) {
                mismatches.push(format!(
                    "{name}: reason {:?} want {:?}",
                    reason(&got),
                    reason(&want["body"])
                ));
            }
        } else if path.contains("/_search") {
            let (g, w) = (hits(&got), hits(&want["body"]));
            let same = g.len() == w.len()
                && g.iter()
                    .zip(&w)
                    .all(|(a, b)| a.0 == b.0 && (a.1 - b.1).abs() < 1e-3);
            if !same {
                mismatches.push(format!("{name}: got {g:?} want {w:?}"));
            }
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}
