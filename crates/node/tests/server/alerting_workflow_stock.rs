//! docs/specs/alerting-workflows AC-9: the workflow routes replayed against the
//! stock 3.10.0 recording (`fixtures/stock-plugins/alerting-workflows.json`).

use std::sync::Arc;

use oss_node::ad_route::WindowSearch;
use oss_rest::RestError;
use serde_json::{Value, json};

use crate::alerting_routes::rig_with;
use crate::alerting_stock::replay;

/// The one-document source index of the recording.
struct OneDoc;

impl WindowSearch for OneDoc {
    fn search(&self, _indices: &[String], _body: &Value) -> Result<Value, RestError> {
        Ok(json!({
            "took": 1, "timed_out": false,
            "_shards": {"total": 1, "successful": 1, "skipped": 0, "failed": 0},
            "hits": {"total": {"value": 1, "relation": "eq"}, "max_score": null, "hits": []},
        }))
    }
}

/// Every step is replayed.
fn all(_: usize) -> bool {
    true
}

/// The steps that still differ, each for a reason the spec lists as a gap:
/// 47 and 51 list a monitor's `associated_workflows` in the plugin's search
/// order, which follows no field of the workflow; this node lists them in
/// the order they were stored.
const GAPS: &[usize] = &[47, 51];

// AC-9
#[test]
fn the_stock_workflow_recording_replays_with_only_the_listed_gaps() {
    let found = replay(
        "alerting-workflows.json",
        all,
        rig_with(Arc::new(OneDoc)),
        &["compat-wf-src"],
    );
    let mut steps: Vec<usize> = found
        .iter()
        .filter_map(|d| d.strip_prefix("step ")?.split(' ').next()?.parse().ok())
        .collect();
    steps.dedup();
    assert_eq!(steps, GAPS, "{}", found.join("\n"));
}
