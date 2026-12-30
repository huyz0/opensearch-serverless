//! The query clauses a monitor search evaluates over one monitor's source.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use std::cmp::Ordering;

use serde_json::{Value, json};

use super::{compare, matches, sort_value};

fn monitor() -> Value {
    json!({
        "name": "Disk Usage High",
        "enabled": true,
        "schedule": {"period": {"interval": 5, "unit": "MINUTES"}},
        "inputs": [{"search": {"indices": ["logs-a", "logs-b"]}}],
        "tags": ["ops", "disk"],
        "owner": null,
        "last_update_time": 1700
    })
}

fn hit(query: Value) -> bool {
    matches(&query, "m1", &monitor()).expect("served")
}

fn refused(query: Value) -> bool {
    matches(&query, "m1", &monitor()).is_err()
}

#[test]
fn a_clause_that_is_not_one_known_object_is_refused() {
    for query in [
        json!([]),
        json!({}),
        json!({"match_all": {}, "match_none": {}}),
        json!({"fuzzy": {"name": "disk"}}),
        json!({"terms": {"tags": "ops"}}),
        json!({"terms": []}),
        json!({"terms": {"tags": ["ops"], "name": ["x"]}}),
        json!({"exists": {}}),
        json!({"bool": {"must": "x"}}),
        json!({"bool": {"must_not": 1}}),
        json!({"bool": {"should": true}}),
    ] {
        assert!(refused(query.clone()), "{query}");
    }
}

#[test]
fn match_all_none_and_ids_match_as_named() {
    assert!(hit(json!({"match_all": {}})));
    assert!(!hit(json!({"match_none": {}})));
    assert!(hit(json!({"ids": {"values": ["m0", "m1"]}})));
    assert!(!hit(json!({"ids": {"values": ["m2"]}})));
    assert!(!hit(json!({"ids": {"values": "m1"}})));
}

#[test]
fn field_clauses_read_the_monitor_path_through_lists() {
    assert!(hit(json!({"term": {"monitor.enabled": true}})));
    assert!(hit(json!({"term": {"enabled": "true"}})));
    assert!(!hit(json!({"term": {"enabled": "false"}})));
    assert!(hit(json!({"term": {"schedule.period.interval": "5"}})));
    assert!(hit(
        json!({"term": {"schedule.period.interval": {"value": 5.0}}})
    ));
    assert!(!hit(json!({"term": {"schedule.period.interval": []}})));
    assert!(hit(
        json!({"terms": {"inputs.search.indices": ["logs-b", "x"]}})
    ));
    assert!(hit(json!({"exists": {"field": "tags"}})));
    assert!(!hit(json!({"exists": {"field": "owner"}})));
    assert!(hit(json!({"match": {"name": {"query": "usage"}}})));
    assert!(hit(json!({"match": {"name": "HIGH memory"}})));
    assert!(!hit(json!({"match": {"name.keyword": "disk"}})));
    assert!(hit(json!({"match": {"name.keyword": "Disk Usage High"}})));
    assert!(hit(json!({"match_phrase": {"name": "usage high"}})));
    assert!(!hit(json!({"match_phrase": {"name": "high usage"}})));
    assert!(hit(json!({"match": {"last_update_time": 1700}})));
    assert!(hit(json!({"prefix": {"name": "Disk"}})));
    assert!(!hit(json!({"prefix": {"name": "disk"}})));
    assert!(hit(json!({"wildcard": {"name": "D?sk*H*"}})));
    assert!(hit(json!({"wildcard": {"tags": "*"}})));
    assert!(!hit(json!({"wildcard": {"name": "Disk"}})));
    assert!(!hit(json!({"wildcard": {"name": "*Low"}})));
}

#[test]
fn a_range_holds_every_bound_it_names() {
    assert!(hit(
        json!({"range": {"last_update_time": {"gte": 1700, "lt": 1800}}})
    ));
    assert!(!hit(json!({"range": {"last_update_time": {"gt": 1700}}})));
    assert!(hit(json!({"range": {"last_update_time": {"lte": 1700}}})));
    assert!(!hit(json!({"range": {"name": {"gte": 1}}})));
    assert!(hit(json!({"range": {"name": {"gte": "D", "lt": "E"}}})));
}

#[test]
fn bool_counts_should_clauses_against_its_minimum() {
    let ops = json!({"term": {"tags": "ops"}});
    let net = json!({"term": {"tags": "net"}});
    assert!(hit(json!({"bool": {}})));
    assert!(hit(
        json!({"bool": {"must": ops.clone(), "must_not": [net.clone()]}})
    ));
    assert!(!hit(json!({"bool": {"filter": [net.clone()]}})));
    assert!(!hit(json!({"bool": {"must_not": ops.clone()}})));
    assert!(hit(json!({"bool": {"should": [net.clone(), ops.clone()]}})));
    assert!(!hit(json!({"bool": {"should": [net.clone()]}})));
    assert!(hit(
        json!({"bool": {"must": [ops.clone()], "should": [net.clone()]}})
    ));
    assert!(!hit(
        json!({"bool": {"should": [net.clone(), ops], "minimum_should_match": 2}})
    ));
    assert!(hit(
        json!({"bool": {"should": [net], "minimum_should_match": 0}})
    ));
}

#[test]
fn sort_values_order_missing_last() {
    let source = monitor();
    let time = sort_value(&source, "last_update_time");
    let name = sort_value(&source, "name");
    assert_eq!(time, Some(json!(1700)));
    assert_eq!(sort_value(&source, "nope"), None);
    assert_eq!(compare(time.as_ref(), Some(&json!(1800))), Ordering::Less);
    assert_eq!(compare(time.as_ref(), name.as_ref()), Ordering::Equal);
    assert_eq!(compare(time.as_ref(), None), Ordering::Less);
    assert_eq!(compare(None, time.as_ref()), Ordering::Greater);
    assert_eq!(compare(None, None), Ordering::Equal);
}
