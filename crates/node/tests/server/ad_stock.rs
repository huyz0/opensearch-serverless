//! docs/specs/anomaly-detection AC-15: the refusals of `_topAnomalies` and
//! the results search replayed against the stock 3.10.0 recording
//! (`fixtures/stock-plugins/ad-results.json`).
//!
//! Only the steps that need no stored result documents are replayed: the
//! recording's results come from historical analysis, which has no native
//! counterpart. The error type and the message of each are compared.

use std::collections::HashMap;
use std::sync::Arc;

use oss_node::ad_route::WindowSearch;
use oss_rest::RestError;
use serde_json::{Value, json};

use super::ad_routes::rig_with;
use crate::support;

/// An index with no result documents.
struct Empty;

impl WindowSearch for Empty {
    fn search(&self, _indices: &[String], _body: &Value) -> Result<Value, RestError> {
        Ok(json!({"hits": {"hits": []}}))
    }
}

/// The steps that create the detectors the others name.
const CREATES: &[usize] = &[0, 1, 2];

/// The steps replayed after them.
fn replayed(i: usize) -> bool {
    matches!(i, 52..=55 | 71 | 99 | 100 | 102 | 103 | 105..=111 | 113..=119)
}

fn fixture() -> Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/stock-plugins/ad-results.json"
    );
    let file = std::fs::File::open(path).expect("fixture");
    serde_json::from_reader(std::io::BufReader::new(file)).expect("json")
}

fn fill(text: &str, ids: &HashMap<&str, String>, open: &str, close: &str) -> String {
    let mut out = text.to_owned();
    for (label, id) in ids {
        out = out.replace(&format!("{open}{label}{close}"), id);
    }
    out
}

/// Every difference between the recording and this node, by step.
fn differences() -> Vec<String> {
    let rig = rig_with(Some(Arc::new(Empty)));
    let recording = fixture();
    let steps = recording["steps"].as_array().expect("steps");
    let mut ids: HashMap<&str, String> = HashMap::new();
    let mut out = Vec::new();
    for (i, step) in steps.iter().enumerate() {
        if !CREATES.contains(&i) && !replayed(i) {
            continue;
        }
        let req = &step["request"];
        let method = req["method"].as_str().expect("method");
        let mut target = fill(req["path"].as_str().expect("path"), &ids, "{", "}");
        if let Some(q) = req["query"].as_object() {
            let pairs: Vec<String> = q
                .iter()
                .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or_default()))
                .collect();
            target = format!("{target}?{}", pairs.join("&"));
        }
        let bytes = match (req.get("raw"), req.get("body")) {
            (Some(raw), _) => Some(raw.as_str().expect("raw").as_bytes().to_vec()),
            (None, Some(b)) => Some(fill(&b.to_string(), &ids, "{", "}").into_bytes()),
            _ => None,
        };
        let got = support::request(rig.server.local_addr(), method, &target, bytes.as_deref());
        let want = &step["response"];
        let name = step["name"].as_str().unwrap_or_default();
        let want_status = want["status"].as_u64().unwrap_or(0);
        if u64::from(got.status) != want_status {
            out.push(format!(
                "step {i} [{name}]: status wanted {want_status}, got {}",
                got.status
            ));
        }
        let got_body: Value = serde_json::from_slice(&got.body).unwrap_or(Value::Null);
        if CREATES.contains(&i) {
            let label = want["body"]["_id"].as_str().expect("id label");
            let label = label.trim_start_matches('<').trim_end_matches('>');
            ids.insert(
                match label {
                    "s" => "s",
                    "h" => "h",
                    _ => "h2",
                },
                got_body["_id"].as_str().expect("an id").to_owned(),
            );
            continue;
        }
        for field in ["type", "reason"] {
            let w = fill(
                want["body"]["error"][field].as_str().unwrap_or_default(),
                &ids,
                "<",
                ">",
            );
            let g = got_body["error"][field].as_str().unwrap_or_default();
            if w != g {
                out.push(format!(
                    "step {i} [{name}]: {field} wanted {w:?}, got {g:?}"
                ));
            }
        }
    }
    out
}

// AC-15
#[test]
fn the_stock_recording_replays_with_only_the_listed_gaps() {
    let found = differences();
    assert_eq!(found, Vec::<String>::new(), "{}", found.join("\n"));
}
