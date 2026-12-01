//! One run of a bucket-level monitor: its composite aggregation paged to the
//! end, then each trigger's script over each bucket (`buckets_path` names the
//! script's parameters), answering the buckets that held.

use lucene_painless::ir::Constant;
use oss_rest::RestError;
use serde_json::{Map, Value, json};

use super::execute::{condition, instant, period_millis};
use super::{AlertingService, alerting};

/// The most buckets one run reads.
const MAX_BUCKETS: usize = 10_000;

/// The value `path` names in a bucket: `_count`, `_key`, or a sub-aggregation
/// (its `value` when it has one).
fn bucket_value(bucket: &Value, path: &str) -> Value {
    match path {
        "_count" => bucket["doc_count"].clone(),
        "_key" => bucket["key"].clone(),
        other => {
            let name = other.split(['.', '>']).next().unwrap_or(other);
            let found = &bucket[name];
            found.get("value").unwrap_or(found).clone()
        }
    }
}

/// A bucket's key as the plugin names it: a composite key's values joined.
fn key_name(bucket: &Value) -> String {
    match &bucket["key"] {
        Value::Object(parts) => parts
            .values()
            .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
            .collect::<Vec<_>>()
            .join("#"),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn params(bucket: &Value, paths: &Value) -> Value {
    let mut out = Map::new();
    for (var, path) in paths.as_object().into_iter().flatten() {
        out.insert(
            var.clone(),
            bucket_value(bucket, path.as_str().unwrap_or_default()),
        );
    }
    Value::Object(out)
}

fn constant_of(value: &Value) -> Constant {
    match value {
        Value::Null => Constant::Null,
        Value::Bool(b) => Constant::Bool(*b),
        Value::Number(n) => n.as_i64().map_or_else(
            || Constant::Double(n.as_f64().unwrap_or(0.0)),
            |i| i32::try_from(i).map_or(Constant::Long(i), Constant::Int),
        ),
        Value::String(s) => Constant::Str(s.clone()),
        Value::Array(items) => Constant::List(items.iter().map(constant_of).collect()),
        Value::Object(members) => Constant::Map(
            members
                .iter()
                .map(|(k, v)| (Constant::Str(k.clone()), constant_of(v)))
                .collect(),
        ),
    }
}

impl AlertingService {
    /// The input search with its composite aggregation `name` paged until a
    /// page is empty or `MAX_BUCKETS` are held.
    fn paged_input(
        &self,
        monitor: &Value,
        (start, end): (i64, i64),
        name: &str,
    ) -> Result<Option<Value>, RestError> {
        let Some(mut first) = self.input_search(monitor, start, end, None)? else {
            return Ok(None);
        };
        loop {
            let held = first["aggregations"][name]["buckets"]
                .as_array()
                .map_or(0, Vec::len);
            let after = first["aggregations"][name]["after_key"].clone();
            if after.is_null() || held >= MAX_BUCKETS {
                return Ok(Some(first));
            }
            let Some(page) = self.input_search(monitor, start, end, Some((name, &after)))? else {
                return Ok(Some(first));
            };
            let more: Vec<Value> = page["aggregations"][name]["buckets"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if more.is_empty() {
                return Ok(Some(first));
            }
            if let Some(buckets) = first["aggregations"][name]["buckets"].as_array_mut() {
                buckets.extend(more);
                buckets.truncate(MAX_BUCKETS);
            }
            first["aggregations"][name]["after_key"] =
                page["aggregations"][name]["after_key"].clone();
        }
    }

    /// One run of a bucket-level `monitor` over the period ending at `end`.
    pub(super) fn run_bucket_monitor(&self, monitor: &Value, end: i64) -> Result<Value, RestError> {
        let start = end.saturating_sub(period_millis(monitor, end));
        let triggers: Vec<&Value> = monitor["triggers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t.get("bucket_level_trigger"))
            .collect();
        let name = triggers
            .iter()
            .find_map(|t| t["condition"]["parent_bucket_path"].as_str())
            .unwrap_or_default()
            .to_owned();
        let Some(mut input) = self.paged_input(monitor, (start, end), &name)? else {
            return Err(alerting(
                400,
                "a bucket-level monitor has a search input",
                None,
            ));
        };
        let buckets: Vec<Value> = input["aggregations"][name.as_str()]["buckets"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let mut answers = Map::new();
        for trigger in triggers {
            let id = trigger["id"].as_str().unwrap_or_default();
            let cond = &trigger["condition"];
            let source = cond["script"]["source"].as_str().unwrap_or_default();
            let parent = cond["parent_bucket_path"].as_str().unwrap_or_default();
            let (mut indices, mut hits, mut error) = (Vec::new(), Map::new(), Value::Null);
            for (at, bucket) in buckets.iter().enumerate() {
                let vars = constant_of(&params(bucket, &cond["buckets_path"]));
                match condition(source, &vars, &Constant::Map(Vec::new())) {
                    Ok(true) => {
                        indices.push(at);
                        hits.insert(
                            key_name(bucket),
                            json!({"agg_alert_content": {
                                "parent_bucket_path": parent,
                                "bucket_keys": [key_name(bucket)],
                                "bucket": bucket,
                            }}),
                        );
                    }
                    Ok(false) => {}
                    Err(text) => {
                        error = Value::String(text);
                        break;
                    }
                }
            }
            if error.is_string() {
                indices.clear();
                hits.clear();
            }
            input["aggregations"][id] =
                json!({"parent_bucket_path": parent, "bucket_indices": indices});
            answers.insert(
                id.to_owned(),
                json!({
                    "name": trigger["name"],
                    "agg_result_buckets": hits,
                    "action_results": {},
                    "error": error,
                }),
            );
        }
        Ok(json!({
            "monitor_name": monitor["name"],
            "period_start": instant(start),
            "period_end": instant(end),
            "error": null,
            "input_results": {
                "results": [input],
                "ppl_query_results": [],
                "ppl_num_results": null,
                "error": null,
            },
            "trigger_results": answers,
        }))
    }
}
