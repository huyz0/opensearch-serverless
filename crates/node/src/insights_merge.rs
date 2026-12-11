//! The answers of several nodes' top queries made one: ordered by the
//! metric, cut, and optionally grouped by tenant or caller id
//! (`docs/specs/query-insights-cluster`).

use std::collections::HashMap;

use serde_json::{Value, json};

use super::insights::Metric;

/// What a group is keyed by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupBy {
    /// The tenant of the searched index.
    Tenant,
    /// The `X-Opaque-Id` header.
    OpaqueId,
}

impl GroupBy {
    /// The value of the `group_by` parameter, none for any other.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "tenant" => Some(Self::Tenant),
            "opaque_id" => Some(Self::OpaqueId),
            _ => None,
        }
    }

    fn key(self, record: &Value) -> String {
        let at = match self {
            Self::Tenant => record.pointer("/x_serverless/tenant"),
            Self::OpaqueId => record.pointer("/labels/X-Opaque-Id"),
        };
        at.and_then(Value::as_str).unwrap_or_default().to_owned()
    }
}

/// What `metric` ranks `record` by, 0 for a record that does not say.
#[must_use]
pub fn value_of(record: &Value, metric: Metric) -> u64 {
    let at = match metric {
        Metric::Latency => "/x_serverless/took_in_nanos",
        Metric::Io => "/x_serverless/store/time_in_nanos",
        Metric::Bytes => "/x_serverless/store/bytes_read",
    };
    record.pointer(at).and_then(Value::as_u64).unwrap_or(0)
}

/// The records of every answer, worst first by `metric`, at most `size`.
#[must_use]
pub fn merge(answers: Vec<Vec<Value>>, metric: Metric, size: usize) -> Vec<Value> {
    let mut all: Vec<Value> = answers.into_iter().flatten().collect();
    all.sort_by_key(|r| std::cmp::Reverse(value_of(r, metric)));
    all.truncate(size);
    all
}

/// The records as groups of `by`: each key's count, sum of the metric (in
/// nanoseconds, or bytes) and worst record, the worst group first, at most
/// `size`.
#[must_use]
pub fn group(records: Vec<Value>, by: GroupBy, metric: Metric, size: usize) -> Vec<Value> {
    let mut groups: HashMap<String, (u64, u64, Value)> = HashMap::new();
    for record in records {
        let v = value_of(&record, metric);
        let entry = groups
            .entry(by.key(&record))
            .or_insert_with(|| (0, 0, Value::Null));
        entry.0 = entry.0.saturating_add(1);
        entry.1 = entry.1.saturating_add(v);
        if entry.2.is_null() || v > value_of(&entry.2, metric) {
            entry.2 = record;
        }
    }
    let mut out: Vec<(String, u64, u64, Value)> = groups
        .into_iter()
        .map(|(k, (count, sum, worst))| (k, count, sum, worst))
        .collect();
    out.sort_by(|a, b| {
        value_of(&b.3, metric)
            .cmp(&value_of(&a.3, metric))
            .then_with(|| a.0.cmp(&b.0))
    });
    out.truncate(size);
    out.into_iter()
        .map(|(key, count, sum, worst)| json!({"key": key, "count": count, "sum": sum, "worst": worst}))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(node: &str, tenant: &str, opaque: &str, took: u64) -> Value {
        json!({
            "node_id": node,
            "labels": {"X-Opaque-Id": opaque},
            "x_serverless": {
                "tenant": tenant,
                "took_in_nanos": took,
                "store": {"time_in_nanos": took.saturating_div(2), "bytes_read": took.saturating_mul(10)}
            }
        })
    }

    // docs/specs/query-insights-cluster AC-2
    #[test]
    fn answers_merge_worst_first_cut_to_size_and_keep_their_nodes() {
        let a = vec![rec("a", "t1", "", 90), rec("a", "t1", "", 10)];
        let b = vec![rec("b", "t2", "", 50), rec("b", "t2", "", 70)];
        let merged = merge(vec![a, b], Metric::Latency, 3);
        let seen: Vec<(&str, u64)> = merged
            .iter()
            .map(|r| (r["node_id"].as_str().unwrap(), value_of(r, Metric::Latency)))
            .collect();
        assert_eq!(seen, [("a", 90), ("b", 70), ("b", 50)]);
        let by_bytes = merge(
            vec![vec![rec("a", "", "", 1), rec("a", "", "", 9)]],
            Metric::Bytes,
            1,
        );
        assert_eq!(value_of(&by_bytes[0], Metric::Bytes), 90);
    }

    // docs/specs/query-insights-cluster AC-6
    #[test]
    fn groups_count_sum_and_keep_the_worst_record_of_each_key() {
        let records = vec![
            rec("a", "t1", "job", 30),
            rec("b", "t1", "job", 80),
            rec("b", "t2", "", 50),
            rec("a", "t3", "other", 5),
        ];
        let by_tenant = group(records.clone(), GroupBy::Tenant, Metric::Latency, 2);
        assert_eq!(by_tenant.len(), 2, "cut to size");
        assert_eq!(by_tenant[0]["key"], "t1");
        assert_eq!(by_tenant[0]["count"], 2);
        assert_eq!(by_tenant[0]["sum"], 110);
        assert_eq!(by_tenant[0]["worst"]["node_id"], "b");
        assert_eq!(by_tenant[1]["key"], "t2");
        let by_id = group(records, GroupBy::OpaqueId, Metric::Latency, 10);
        let keys: Vec<&str> = by_id.iter().map(|g| g["key"].as_str().unwrap()).collect();
        assert_eq!(
            keys,
            ["job", "", "other"],
            "a record with none groups under the empty key"
        );
        assert!(GroupBy::parse("shape").is_none());
    }
}
