//! New Faiss HNSW fields refuse before descriptor changes; existing contracts survive.

use super::*;
use oss_format::IndexRecord;
use serde_json::{Value, json};
use std::borrow::Cow;

const FIELD: &str = r#"{"type":"knn_vector","dimension":3,"method":{"name":"hnsw","engine":"faiss","parameters":{"m":4,"ef_search":19}}}"#;

fn state(r: &Rig) -> (u64, Vec<u8>) {
    let mut bytes = vec![0; BUF];
    let read = r
        .store
        .read_register("indices/legacy", &mut bytes)
        .unwrap()
        .unwrap();
    bytes.truncate(read.len);
    (read.generation, bytes)
}

fn snapshot(r: &Rig) -> ([u64; 7], u64) {
    (
        S3Op::ALL.map(|op| r.store.meter().count(op)),
        r.store.meter().bytes_read(),
    )
}

fn cost(r: &Rig, before: ([u64; 7], u64), puts: u64, payload: usize) {
    let after = snapshot(r);
    assert_eq!(
        std::array::from_fn::<_, 7, _>(|i| after.0[i].saturating_sub(before.0[i])),
        [1, 0, 0, puts, 0, 0, 0]
    );
    assert_eq!(
        after.1.saturating_sub(before.1),
        payload.saturating_add(8) as u64
    );
}

#[test]
fn new_engine_contracts_refuse_and_mixed_updates_are_atomic() {
    let r = rig_knn(&MemoryBudget::new(&support::budget_config()), BUF, true);
    for (name, field) in [
        ("faiss", FIELD.to_owned()),
        ("default", FIELD.replace(r#""engine":"faiss","#, "")),
    ] {
        let body = format!(
            r#"{{"settings":{{"index.knn":true}},"mappings":{{"properties":{{"v":{field}}}}}}}"#
        );
        let reply = call(&r, "PUT", &format!("/{name}"), Some(&body));
        assert_eq!(reply.status, 400, "{}", reply.text());
        assert!(
            reply.text().contains("native Faiss graph storage"),
            "{}",
            reply.text()
        );
        assert_eq!(call(&r, "HEAD", &format!("/{name}"), None).status, 404);
    }
    for (name, field) in [
        (
            "lucene",
            FIELD
                .replace("faiss", "lucene")
                .replace(r#","ef_search":19"#, ""),
        ),
        (
            "minimal",
            r#"{"type":"knn_vector","dimension":3}"#.to_owned(),
        ),
    ] {
        let mut field: Value = serde_json::from_str(&field).unwrap();
        if let Some(params) = field
            .get_mut("method")
            .and_then(|m| m.get_mut("parameters"))
            .and_then(Value::as_object_mut)
        {
            params.remove("ef_search");
        }
        let body = json!({"settings":{"index.knn":true},"mappings":{"properties":{"v":field}}});
        let reply = call(&r, "PUT", &format!("/{name}"), Some(&body.to_string()));
        assert_eq!(reply.status, 200, "{}", reply.text());
    }
    let mut index = IndexRecord::new("legacy", "legacy-uuid", 1);
    let raw = format!(r#"{{"properties":{{"v":{FIELD}}}}}"#);
    index.mapping = Some(Cow::Borrowed(&raw));
    r.descriptors.create(&index, 1, &mut vec![0; BUF]).unwrap();
    let original = state(&r);
    let mixed = json!({"properties":{"unrelated":{"type":"keyword"},"new":serde_json::from_str::<Value>(FIELD).unwrap()}}).to_string();
    let before = snapshot(&r);
    let refused = call(&r, "PUT", "/legacy/_mapping", Some(&mixed));
    assert_eq!(refused.status, 501, "{}", refused.text());
    assert!(
        refused.text().contains("native Faiss graph storage"),
        "{}",
        refused.text()
    );
    cost(&r, before, 0, original.1.len());
    assert_eq!(state(&r), original);
    let before = snapshot(&r);
    let echo = call(&r, "PUT", "/legacy/_mapping", Some(&raw));
    assert_eq!(echo.status, 200, "{}", echo.text());
    cost(&r, before, 0, original.1.len());
    assert_eq!(state(&r), original);
    let before = snapshot(&r);
    let scalar = call(
        &r,
        "PUT",
        "/legacy/_mapping",
        Some(r#"{"properties":{"unrelated":{"type":"keyword"}}}"#),
    );
    assert_eq!(scalar.status, 200, "{}", scalar.text());
    cost(&r, before, 1, original.1.len());
    let after = state(&r);
    assert!(after.0 > original.0);
    let mapping: Value = serde_json::from_str(&record(&r, "legacy").unwrap().2.unwrap()).unwrap();
    assert_eq!(mapping["properties"]["v"]["method"]["engine"], "faiss");
    assert_eq!(
        mapping["properties"]["v"]["method"]["parameters"]["ef_search"],
        19
    );
}

#[test]
fn ordinary_large_mapping_updates_need_no_template_comparison_allowance() {
    let mut config = support::budget_config();
    config = config
        // Existing edge buffers charge491552 bytes for this four-worker rig.
        // Admit its normal chunk/descriptor work, but not4x stored metadata.
        .with_pool(oss_mem::Pool::RequestBodies, 704 << 10)
        .unwrap();
    let budget = MemoryBudget::new(&config);
    let r = rig_knn(&budget, BUF, true);
    let raw =
        json!({"_meta":{"padding":"x".repeat(32 << 10)},"properties":{"old":{"type":"keyword"}}})
            .to_string();
    let mut index = IndexRecord::new("legacy", "legacy-uuid", 1);
    index.mapping = Some(Cow::Borrowed(&raw));
    r.descriptors.create(&index, 1, &mut vec![0; BUF]).unwrap();
    let original = state(&r);
    let before = snapshot(&r);
    let echo = call(
        &r,
        "PUT",
        "/legacy/_mapping",
        Some(r#"{"properties":{"old":{"type":"keyword"}}}"#),
    );
    assert_eq!(echo.status, 200, "{}", echo.text());
    cost(&r, before, 0, original.1.len());
    assert_eq!(state(&r), original);
    let before = snapshot(&r);
    let update = call(
        &r,
        "PUT",
        "/legacy/_mapping",
        Some(r#"{"properties":{"new":{"type":"keyword"}}}"#),
    );
    assert_eq!(update.status, 200, "{}", update.text());
    cost(&r, before, 1, original.1.len());
}

#[test]
fn a_comparison_capacity_refusal_is_typed_and_leaves_the_descriptor_unchanged() {
    let config = support::budget_config()
        .with_pool(oss_mem::Pool::RequestBodies, 704 << 10)
        .unwrap();
    let budget = MemoryBudget::new(&config);
    let r = rig_knn(&budget, BUF, true);
    let meta: serde_json::Map<String, Value> =
        (0..3000).map(|i| (format!("k{i}"), json!("v"))).collect();
    let field = json!({"type":"knn_vector","dimension":3,"meta":meta,
        "method":{"name":"hnsw","engine":"faiss"}})
    .to_string();
    let original_body =
        format!(r#"{{"dynamic_templates":[{{"v":{{"match":"v*","mapping":{field}}}}}]}}"#);
    let mut index = IndexRecord::new("legacy", "legacy-uuid", 1);
    index.mapping = Some(Cow::Borrowed(&original_body));
    r.descriptors.create(&index, 1, &mut vec![0; BUF]).unwrap();
    let original = state(&r);
    let before = snapshot(&r);
    let echo = call(&r, "PUT", "/legacy/_mapping", Some(&original_body));
    assert_eq!(echo.status, 200, "{}", echo.text());
    cost(&r, before, 0, original.1.len());
    assert_eq!(state(&r), original);
    // Only object member order differs; an admitted semantic comparison
    // would recognize the same template, but it must reserve its arrays first.
    let reordered =
        format!(r#"{{"dynamic_templates":[{{"v":{{"mapping":{field},"match":"v*"}}}}]}}"#);
    let before = snapshot(&r);
    let refused = call(&r, "PUT", "/legacy/_mapping", Some(&reordered));
    assert_eq!(refused.status, 429, "{}", refused.text());
    let body: Value = serde_json::from_str(&refused.text()).unwrap();
    assert_eq!(body["error"]["type"], "circuit_breaking_exception");
    assert_eq!(body["error"]["bytes_limit"].as_u64(), Some(704 << 10));
    assert!(body["error"]["bytes_wanted"].as_u64().unwrap() > (704 << 10));
    assert_eq!(body["error"]["durability"], "TRANSIENT");
    assert!(refused.text().contains("legacy template comparison"));
    cost(&r, before, 0, original.1.len());
    assert_eq!(state(&r), original);
}

#[test]
fn reordered_template_members_can_rewrite_only_the_descriptor_at_existing_cost() {
    let r = rig_knn(&MemoryBudget::new(&support::budget_config()), BUF, true);
    let raw = r#"{"dynamic_templates":[{"v":{"match":"v*","mapping":{"type":"knn_vector","dimension":3,"method":{"engine":"faiss","name":"hnsw"}}}}]}"#;
    let mut index = IndexRecord::new("legacy", "legacy-uuid", 1);
    index.mapping = Some(Cow::Borrowed(raw));
    r.descriptors.create(&index, 1, &mut vec![0; BUF]).unwrap();
    let original = state(&r);
    let reordered = r#"{"dynamic_templates":[{"v":{"mapping":{"method":{"name":"hnsw","engine":"faiss"},"dimension":3,"type":"knn_vector"},"match":"v*"}}]}"#;
    let before = snapshot(&r);
    let reply = call(&r, "PUT", "/legacy/_mapping", Some(reordered));
    assert_eq!(reply.status, 200, "{}", reply.text());
    cost(&r, before, 1, original.1.len());
    assert!(state(&r).0 > original.0);
    let actual: Value = serde_json::from_str(&record(&r, "legacy").unwrap().2.unwrap()).unwrap();
    assert_eq!(actual, serde_json::from_str::<Value>(raw).unwrap());
}
