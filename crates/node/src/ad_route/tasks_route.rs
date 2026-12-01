//! `GET|POST /detectors/tasks/_search`: a search of the task index, through
//! the node's own search.
//!
//! No task is run natively (a historical analysis has no counterpart), so the
//! index is never written here and an index that does not exist answers as
//! the plugin's empty one does: no hits, and no bucket for each aggregation.

use oss_rest::{JSON, Request, Response, RestError};
use serde_json::{Map, Value, json};

use super::{AdService, bad};
use crate::route_util::{read_body, refuse};

/// The plugin's index of tasks.
const TASK_INDEX: &str = ".opendistro-anomaly-detection-state";

/// The most bytes of a search body.
const MAX_QUERY_BYTES: usize = 1 << 16;

/// The most bytes of an answer, held until it is written.
const MAX_ANSWER_BYTES: usize = 8 << 20;

/// The answer of a search over no task: no hits, and an empty answer for each
/// `terms` aggregation the body names.
fn empty(body: &Value) -> Value {
    let mut out = json!({
        "took": 0,
        "timed_out": false,
        "_shards": {"total": 0, "successful": 0, "skipped": 0, "failed": 0},
        "hits": {"total": {"value": 0, "relation": "eq"}, "max_score": null, "hits": []}
    });
    let aggs = body
        .get("aggs")
        .or_else(|| body.get("aggregations"))
        .and_then(Value::as_object);
    if let Some(aggs) = aggs {
        let mut answers = Map::new();
        for (name, agg) in aggs {
            if agg.get("terms").is_some() {
                answers.insert(
                    name.clone(),
                    json!({"doc_count_error_upper_bound": 0, "sum_other_doc_count": 0, "buckets": []}),
                );
            }
        }
        out["aggregations"] = Value::Object(answers);
    }
    out
}

impl AdService {
    /// A search of the task index, as the body asks; an index nothing has
    /// written is an empty answer.
    pub(crate) fn tasks(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let raw = read_body(
            req,
            MAX_QUERY_BYTES,
            "the body is over the limit for a search",
        )?;
        let body: Value = if raw.is_empty() {
            json!({})
        } else {
            serde_json::from_slice(&raw).map_err(|e| bad(format!("invalid body: {e}")))?
        };
        let search = self.search.as_ref().ok_or_else(|| {
            refuse(
                500,
                "ad_source_unavailable",
                "this node cannot search for tasks",
            )
        })?;
        // The answer is held until it is written.
        req.body().reserve(MAX_ANSWER_BYTES)?;
        let answer = match search.search(&[TASK_INDEX.to_owned()], &body) {
            Ok(answer) => answer,
            Err(e) if e.status() == 404 => empty(&body),
            Err(e) => return Err(e),
        };
        resp.send(200, JSON, answer.to_string().as_bytes())
    }
}
