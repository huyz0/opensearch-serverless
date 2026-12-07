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

#[test]
fn mapping_updates_on_an_exact_only_index_follow_the_stock_setting() {
    let r = rig_knn(&MemoryBudget::new(&support::budget_config()), BUF, true);
    let stock: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../fixtures/stock-plugins/exact-only-update-recording.json"
    ))
    .expect("stock recording");
    for case in stock["cases"].as_array().unwrap() {
        let path = case["path"].as_str().unwrap();
        if !matches!(
            path,
            "/flat" | "/flat/_mapping" | "/flat-dv-false" | "/flat-dv-false/_mapping"
        ) {
            continue;
        }
        let method = case["method"].as_str().unwrap();
        let request = (!case["request"].is_null()).then(|| case["request"].to_string());
        let reply = call(&r, method, path, request.as_deref());
        assert_eq!(
            u64::from(reply.status),
            case["status"].as_u64().unwrap(),
            "{method} {path}: {}",
            reply.text()
        );
        let actual: serde_json::Value = serde_json::from_str(&reply.text()).unwrap();
        let expected = &case["response"];
        if reply.status == 400 {
            assert_eq!(actual["error"]["type"], expected["type"]);
            assert_eq!(actual["error"]["reason"], expected["reason"]);
        } else if method == "GET" {
            assert_eq!(&actual, expected);
        }
    }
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

// docs/specs/index-knn-setting AC-4
#[test]
fn a_settings_update_refuses_index_knn_and_changes_nothing() {
    use oss_blob::{BlobStore, Emulator};
    use oss_meta::{DeleteMode, DescriptorStore, PitClock};
    use oss_node::index_route::{IndexService, routes as index_routes};
    use oss_node::settings_route::{SettingsService, routes as settings_routes};
    use oss_rest::{Router, Server};
    use std::net::TcpListener;
    use std::sync::Arc;

    let store = Arc::new(Emulator::new(1 << 28, 5));
    let descriptors = || {
        DescriptorStore::new(
            Arc::clone(&store) as Arc<dyn BlobStore>,
            "",
            DeleteMode::Conditional,
        )
        .expect("names")
    };
    let clock: PitClock = Arc::new(|| 1);
    let indices = Arc::new(IndexService::new(descriptors(), clock, BUF).with_knn(true));
    let settings = Arc::new(SettingsService::new(descriptors(), BUF, false));
    let router = index_routes(Router::new(), indices).expect("routes");
    let router = settings_routes(router, &settings).expect("routes");
    let server = Server::start(
        TcpListener::bind("127.0.0.1:0").expect("binds"),
        support::server_config(),
        router,
        &MemoryBudget::new(&support::budget_config()),
    )
    .expect("starts");
    let send = |method: &str, target: &str, body: &str| {
        support::request(server.local_addr(), method, target, Some(body.as_bytes()))
    };
    assert_eq!(
        send("PUT", "/v", &knn_create(r#"{"index.knn":true}"#)).status,
        200
    );
    let mut buf = vec![0u8; BUF];
    let before = descriptors()
        .get("v", &mut buf)
        .expect("read")
        .map(|r| r.settings.to_vec());
    let refused = send("PUT", "/v/_settings", r#"{"index.knn":false}"#);
    assert_eq!(refused.status, 501, "{}", refused.text());
    assert!(refused.text().contains("index.knn"), "{}", refused.text());
    let after = descriptors()
        .get("v", &mut buf)
        .expect("read")
        .map(|r| r.settings.to_vec());
    assert_eq!(before, after);
}
