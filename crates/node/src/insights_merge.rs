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

/// How long a live search has run, 0 for an entry that does not say.
#[must_use]
pub fn running_of(record: &Value) -> u64 {
    record
        .pointer("/x_serverless/running_time_in_nanos")
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

/// What the records of an answer are ranked by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rank {
    /// A top queries metric.
    Metric(Metric),
    /// The time a live search has run.
    Running,
}

impl Rank {
    /// The ranking value of `record`.
    #[must_use]
    pub fn of(self, record: &Value) -> u64 {
        match self {
            Self::Metric(m) => value_of(record, m),
            Self::Running => running_of(record),
        }
    }
}

/// The records of every answer, worst first by `rank`, at most `size`.
#[must_use]
pub fn merge(answers: Vec<Vec<Value>>, rank: Rank, size: usize) -> Vec<Value> {
    let mut all: Vec<Value> = answers.into_iter().flatten().collect();
    all.sort_by_key(|r| std::cmp::Reverse(rank.of(r)));
    all.truncate(size);
    all
}

/// The records as groups of `by`: each key's count, sum of the metric (in
/// nanoseconds, or bytes) and worst record, the worst group first, at most
/// `size`.
#[must_use]
pub fn group(records: Vec<Value>, by: GroupBy, rank: Rank, size: usize) -> Vec<Value> {
    let mut groups: HashMap<String, (u64, u64, Value)> = HashMap::new();
    for record in records {
        let v = rank.of(&record);
        let entry = groups
            .entry(by.key(&record))
            .or_insert_with(|| (0, 0, Value::Null));
        entry.0 = entry.0.saturating_add(1);
        entry.1 = entry.1.saturating_add(v);
        if entry.2.is_null() || v > rank.of(&entry.2) {
            entry.2 = record;
        }
    }
    let mut out: Vec<(String, u64, u64, Value)> = groups
        .into_iter()
        .map(|(k, (count, sum, worst))| (k, count, sum, worst))
        .collect();
    out.sort_by(|a, b| {
        rank.of(&b.3)
            .cmp(&rank.of(&a.3))
            .then_with(|| a.0.cmp(&b.0))
    });
    out.truncate(size);
    out.into_iter()
        .map(|(key, count, sum, worst)| json!({"key": key, "count": count, "sum": sum, "worst": worst}))
        .collect()
}

/// `records` that belong to `trace`; all of them when `trace` is empty.
pub fn only_trace(mut records: Vec<Value>, trace: &str) -> Vec<Value> {
    if !trace.is_empty() {
        records
            .retain(|r| r.pointer("/x_serverless/trace_id").and_then(Value::as_str) == Some(trace));
    }
    records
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
    // docs/specs/query-insights-trace AC-1: a peer that ignored the filter
    // does not leak other traces.
    #[test]
    fn records_of_other_traces_are_dropped_whatever_the_peer_sent() {
        let rec = |t: &str| json!({"x_serverless": {"trace_id": t}});
        let kept = only_trace(vec![rec("aa"), rec("bb"), json!({})], "aa");
        assert_eq!(kept, vec![rec("aa")]);
        assert_eq!(only_trace(vec![rec("aa"), rec("bb")], "").len(), 2);
    }

    // docs/specs/query-insights-live AC-4: running searches merge longest first.
    #[test]
    fn running_searches_merge_by_running_time_and_group_by_the_key() {
        let live = |node: &str, opaque: &str, ns: u64| {
            json!({"node_id": node, "labels": {"X-Opaque-Id": opaque},
                   "x_serverless": {"tenant": "", "running_time_in_nanos": ns}})
        };
        let a = vec![live("a", "j1", 5), live("a", "j2", 90)];
        let b = vec![live("b", "j1", 50)];
        let merged = merge(vec![a, b], Rank::Running, 2);
        let times: Vec<u64> = merged.iter().map(running_of).collect();
        assert_eq!(times, [90, 50]);
        let grouped = group(
            vec![live("a", "j1", 5), live("b", "j1", 50)],
            GroupBy::OpaqueId,
            Rank::Running,
            5,
        );
        assert_eq!(grouped.len(), 1);
    }

    #[test]
    fn answers_merge_worst_first_cut_to_size_and_keep_their_nodes() {
        let a = vec![rec("a", "t1", "", 90), rec("a", "t1", "", 10)];
        let b = vec![rec("b", "t2", "", 50), rec("b", "t2", "", 70)];
        let merged = merge(vec![a, b], Rank::Metric(Metric::Latency), 3);
        let seen: Vec<(&str, u64)> = merged
            .iter()
            .map(|r| (r["node_id"].as_str().unwrap(), value_of(r, Metric::Latency)))
            .collect();
        assert_eq!(seen, [("a", 90), ("b", 70), ("b", 50)]);
        let by_bytes = merge(
            vec![vec![rec("a", "", "", 1), rec("a", "", "", 9)]],
            Rank::Metric(Metric::Bytes),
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
        let by_tenant = group(
            records.clone(),
            GroupBy::Tenant,
            Rank::Metric(Metric::Latency),
            2,
        );
        assert_eq!(by_tenant.len(), 2, "cut to size");
        assert_eq!(by_tenant[0]["key"], "t1");
        assert_eq!(by_tenant[0]["count"], 2);
        assert_eq!(by_tenant[0]["sum"], 110);
        assert_eq!(by_tenant[0]["worst"]["node_id"], "b");
        assert_eq!(by_tenant[1]["key"], "t2");
        let by_id = group(
            records,
            GroupBy::OpaqueId,
            Rank::Metric(Metric::Latency),
            10,
        );
        let keys: Vec<&str> = by_id.iter().map(|g| g["key"].as_str().unwrap()).collect();
        assert_eq!(
            keys,
            ["job", "", "other"],
            "a record with none groups under the empty key"
        );
        assert!(GroupBy::parse("shape").is_none());
    }
}
