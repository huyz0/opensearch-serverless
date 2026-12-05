//! Stored omitted engines retain the same reader interpretation across HTTP updates.

use super::*;
use oss_format::IndexRecord;
use oss_reader::mapping::{KnnField, Mapping};
use serde_json::Value;
use std::borrow::Cow;

const RAW: &str = r#"{"properties":{"v":{"type":"knn_vector","dimension":3,"method":{"name":"hnsw","space_type":"cosinesimil","parameters":{"ef_search":19,"m":4,"encoder":{"name":"flat"}}}}}}"#;

fn seed(r: &Rig) {
    let mut index = IndexRecord::new("legacy", "legacy-uuid", 1);
    index.mapping = Some(Cow::Borrowed(RAW));
    r.descriptors.create(&index, 1, &mut vec![0; BUF]).unwrap();
}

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

fn cost(r: &Rig, before: ([u64; 7], u64), puts: u64, bytes: usize) {
    let after = snapshot(r);
    let delta: [u64; 7] = std::array::from_fn(|i| after.0[i].saturating_sub(before.0[i]));
    assert_eq!(delta, [1, 0, 0, puts, 0, 0, 0]);
    // Tagged registers meter the eight-byte generation header as well as
    // the payload returned by read_register (register::GENERATION_BYTES).
    assert_eq!(
        after.1.saturating_sub(before.1),
        bytes.saturating_add(8) as u64
    );
}

fn reader(raw: &str) -> KnnField {
    Mapping::from_json(raw)
        .unwrap()
        .get("v")
        .unwrap()
        .knn
        .unwrap()
}

#[test]
fn echo_update_and_refusal_preserve_the_reader_engine_and_exact_metadata_cost() {
    let r = rig_knn(&MemoryBudget::new(&support::budget_config()), BUF, true);
    seed(&r);
    let original = state(&r);
    let before_reader = reader(RAW);
    let get = call(&r, "GET", "/legacy/_mapping", None);
    assert_eq!(get.status, 200, "{}", get.text());
    let get: Value = serde_json::from_str(&get.text()).unwrap();
    let echoed = get["legacy"]["mappings"].to_string();
    let before = snapshot(&r);
    let echo = call(&r, "PUT", "/legacy/_mapping", Some(&echoed));
    assert_eq!(echo.status, 200, "{}", echo.text());
    cost(&r, before, 0, original.1.len());
    assert_eq!(state(&r), original);

    let before = snapshot(&r);
    let scalar = call(
        &r,
        "PUT",
        "/legacy/_mapping",
        Some(r#"{"properties":{"other":{"type":"keyword"}}}"#),
    );
    assert_eq!(scalar.status, 200, "{}", scalar.text());
    cost(&r, before, 1, original.1.len());
    let after = state(&r);
    assert!(after.0 > original.0);
    let held = record(&r, "legacy").unwrap().2.unwrap();
    assert_eq!(
        reader(&held),
        before_reader,
        "an unrelated update keeps the effective reader mapping"
    );
    let mapping: Value = serde_json::from_str(&held).unwrap();
    let method = &mapping["properties"]["v"]["method"];
    assert!(method.get("engine").is_none());
    assert_eq!(method["parameters"]["ef_search"], 19);
    assert_eq!(method["parameters"]["encoder"]["name"], "flat");

    let before = snapshot(&r);
    let refused = call(
        &r,
        "PUT",
        "/legacy/_mapping",
        Some(&RAW.replace("\"m\":4", "\"m\":8")),
    );
    assert_eq!(refused.status, 400, "{}", refused.text());
    cost(&r, before, 0, after.1.len());
    assert_eq!(state(&r), after);
}
