//! The value a bucket-level trigger's `buckets_path` names in a bucket, and
//! what its `gap_policy` does when a bucket has none.
//!
//! A path is `_count`, `_key`, or sub-aggregations joined by `>` ending in a
//! name that is a single-value metric (its `value`) or `name.metric` for a
//! multi-value one.

use serde_json::{Map, Value};

/// What to do with a bucket whose path names nothing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Gap {
    /// Leave the bucket out of the trigger's evaluation (the default).
    Skip,
    /// Read the missing value as zero.
    InsertZeros,
}

impl Gap {
    /// The policy a condition names; anything else is the default.
    pub(super) fn of(condition: &Value) -> Self {
        match condition["gap_policy"].as_str() {
            Some(p) if p.eq_ignore_ascii_case("insert_zeros") => Self::InsertZeros,
            _ => Self::Skip,
        }
    }
}

/// The number or string `path` names in `bucket`, none when it names nothing
/// or a null.
fn resolve(bucket: &Value, path: &str) -> Option<Value> {
    match path {
        "_count" => return Some(bucket["doc_count"].clone()),
        "_key" => return Some(bucket["key"].clone()),
        _ => {}
    }
    let mut steps = path.split('>').peekable();
    let mut at = bucket;
    while let Some(step) = steps.next() {
        let last = steps.peek().is_none();
        let (name, metric) = match step.split_once('.') {
            Some((n, m)) if last => (n, Some(m)),
            _ => (step, None),
        };
        let found = match name {
            "_count" if last => &at["doc_count"],
            "_key" if last => &at["key"],
            _ => at.get(name)?,
        };
        if !last {
            at = found;
            continue;
        }
        let value = match metric {
            Some(m) => found.get(m).or_else(|| found["values"].get(m))?,
            None => found.get("value").unwrap_or(found),
        };
        return (!value.is_null()).then(|| value.clone());
    }
    None
}

/// The parameters of a script over `bucket`: each variable of `paths` with
/// its value. `None` when `gap` skips the bucket for a missing one.
pub(super) fn params(bucket: &Value, paths: &Value, gap: Gap) -> Option<Value> {
    let mut out = Map::new();
    for (var, path) in paths.as_object().into_iter().flatten() {
        let value = match resolve(bucket, path.as_str().unwrap_or_default()) {
            Some(v) => v,
            None if gap == Gap::InsertZeros => Value::from(0),
            None => return None,
        };
        out.insert(var.clone(), value);
    }
    Some(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn bucket() -> Value {
        json!({
            "key": {"city": "x"}, "doc_count": 3,
            "total": {"value": 10.5},
            "empty": {"value": null},
            "stats": {"avg": 2.0, "max": 4.0},
            "per_day": {"doc_count": 2, "sales": {"value": 7}},
        })
    }

    #[test]
    fn a_path_names_a_count_a_key_a_metric_or_a_nested_one() {
        let b = bucket();
        for (path, want) in [
            ("_count", json!(3)),
            ("_key", json!({"city": "x"})),
            ("total", json!(10.5)),
            ("total.value", json!(10.5)),
            ("stats.max", json!(4.0)),
            ("per_day>sales", json!(7)),
            ("per_day>_count", json!(2)),
        ] {
            assert_eq!(resolve(&b, path), Some(want), "{path}");
        }
        for path in ["nope", "empty", "stats.min", "per_day>nope", "nope>sales"] {
            assert_eq!(resolve(&b, path), None, "{path}");
        }
    }

    #[test]
    fn a_gap_skips_the_bucket_or_reads_zero() {
        let b = bucket();
        let paths = json!({"a": "total", "b": "empty"});
        assert_eq!(params(&b, &paths, Gap::Skip), None);
        assert_eq!(
            params(&b, &paths, Gap::InsertZeros),
            Some(json!({"a": 10.5, "b": 0}))
        );
        assert_eq!(
            params(&b, &json!({"a": "total"}), Gap::Skip),
            Some(json!({"a": 10.5}))
        );
        assert_eq!(
            Gap::of(&json!({"gap_policy": "INSERT_ZEROS"})),
            Gap::InsertZeros
        );
        assert_eq!(Gap::of(&json!({"gap_policy": "skip"})), Gap::Skip);
        assert_eq!(Gap::of(&json!({})), Gap::Skip);
    }
}
