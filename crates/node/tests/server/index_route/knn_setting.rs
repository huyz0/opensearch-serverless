//! docs/specs/index-knn-setting: a create accepts `index.knn`.

use super::{BUF, Rig, call, record, rig, rig_knn};
use crate::support;

use oss_mem::MemoryBudget;

const KNN_MAPPING: &str = r#"{"mappings":{"properties":{"v":{"type":"knn_vector","dimension":3,"method":{"name":"hnsw","engine":"lucene","space_type":"l2"}}}}}"#;

// docs/specs/knn-vector-index AC-4
#[test]
fn a_knn_vector_mapping_is_refused_unless_the_node_setting_is_on() {
    let off = rig();
    let refused = call(&off, "PUT", "/vec", Some(KNN_MAPPING));
    assert_ne!(refused.status, 200);
    assert!(record(&off, "vec").is_none());
    let on = rig_knn(&MemoryBudget::new(&support::budget_config()), BUF, true);
    let made = call(&on, "PUT", "/vec", Some(KNN_MAPPING));
    assert_eq!(made.status, 200, "{}", String::from_utf8_lossy(&made.body));
    assert!(record(&on, "vec").is_some());
}

fn settings_of(r: &Rig, name: &str) -> String {
    let mut buf = vec![0u8; BUF];
    let rec = r
        .descriptors
        .get(name, &mut buf)
        .expect("read")
        .expect("there");
    String::from_utf8_lossy(rec.settings).into_owned()
}

fn knn_create(settings: &str) -> String {
    format!(
        r#"{{"settings":{settings},"mappings":{{"properties":{{"v":{{"type":"knn_vector","dimension":3,"method":{{"name":"hnsw","engine":"lucene","space_type":"l2"}}}}}}}}}}"#
    )
}

// docs/specs/index-knn-setting AC-1
#[test]
fn index_knn_true_is_accepted_at_create_and_kept_in_the_descriptor() {
    let r = rig_knn(&MemoryBudget::new(&support::budget_config()), BUF, true);
    for (name, settings) in [
        ("flat", r#"{"index.knn":true}"#),
        ("nested", r#"{"index":{"knn":true}}"#),
        ("short", r#"{"knn":"true"}"#),
    ] {
        let made = call(&r, "PUT", &format!("/{name}"), Some(&knn_create(settings)));
        assert_eq!(made.status, 200, "{name}: {}", made.text());
        let held = settings_of(&r, name);
        assert!(held.contains(r#""index.knn":"true""#), "{name}: {held}");
    }
}

// docs/specs/index-knn-setting AC-2
#[test]
fn index_knn_false_refuses_a_method_with_the_plugins_words() {
    let r = rig_knn(&MemoryBudget::new(&support::budget_config()), BUF, true);
    let refused = call(
        &r,
        "PUT",
        "/off",
        Some(&knn_create(r#"{"index.knn":false}"#)),
    );
    assert_eq!(refused.status, 400, "{}", refused.text());
    assert!(
        refused
            .text()
            .contains("Cannot set modelId or method parameters when index.knn setting is false"),
        "{}",
        refused.text()
    );
    assert!(record(&r, "off").is_none());
    let plain = call(
        &r,
        "PUT",
        "/plain",
        Some(
            r#"{"settings":{"index.knn":false},"mappings":{"properties":{"t":{"type":"keyword"}}}}"#,
        ),
    );
    assert_eq!(plain.status, 200, "{}", plain.text());
}

// docs/specs/index-knn-setting AC-3
#[test]
fn index_knn_that_is_no_boolean_is_refused() {
    let r = rig_knn(&MemoryBudget::new(&support::budget_config()), BUF, true);
    let refused = call(
        &r,
        "PUT",
        "/bad",
        Some(&knn_create(r#"{"index.knn":"yes"}"#)),
    );
    assert_eq!(refused.status, 400, "{}", refused.text());
    assert!(refused.text().contains("index.knn"), "{}", refused.text());
    assert!(record(&r, "bad").is_none());
}
