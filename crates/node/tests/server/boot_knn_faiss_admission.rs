//! Stored shared-template definitions receive fresh validation at concrete create.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::support;
use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;
use serde_json::Value;

fn boot(root: &std::path::Path) -> Node {
    let root = root.display().to_string();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                "OSS_KNN" => "true",
                "OSS_WRITER_MERGE_SEGMENTS_PER_TIER" => "2",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("config");
    start(&config).expect("node")
}

fn omit_stored_engine(root: &std::path::Path) {
    use oss_blob::{BlobStore, FsStore};
    use oss_meta::{DeleteMode, DescriptorStore, Target};
    use std::{borrow::Cow, sync::Arc};

    let store = Arc::new(FsStore::new(root).unwrap()) as Arc<dyn BlobStore>;
    let descriptors = DescriptorStore::new(store, "", DeleteMode::Conditional).unwrap();
    let mut buf = vec![0; 1 << 16];
    let held = descriptors.resolve("legacy", &mut buf).unwrap();
    let Target::Index(mut record) = held.target else {
        panic!("legacy index")
    };
    let mut mapping: Value = serde_json::from_str(record.mapping.as_deref().unwrap()).unwrap();
    mapping["properties"]["v"]["method"]
        .as_object_mut()
        .unwrap()
        .remove("engine");
    record.mapping = Some(Cow::Owned(mapping.to_string()));
    assert!(
        descriptors
            .update(
                oss_meta::HeldAt::unsealed(held.generation),
                &record,
                &mut vec![0; 1 << 16]
            )
            .unwrap()
            .is_some()
    );
}

fn segments(node: &Node) -> usize {
    let reply = call(
        node,
        "GET",
        "/_cat/segments/legacy?format=json&h=segment",
        None,
    );
    assert_eq!(reply.status, 200, "{}", reply.text());
    serde_json::from_str::<Value>(&reply.text())
        .unwrap()
        .as_array()
        .unwrap()
        .len()
}

fn hits_now(node: &Node) -> Value {
    let reply = call(
        node,
        "POST",
        "/legacy/_search",
        Some(r#"{"size":10,"query":{"knn":{"v":{"vector":[0,0,0],"k":10}}}}"#),
    );
    assert_eq!(reply.status, 200, "{}", reply.text());
    serde_json::from_str::<Value>(&reply.text()).unwrap()["hits"]["hits"].clone()
}

#[test]
#[ignore = "slow"]
fn legacy_faiss_and_omitted_engine_graphs_keep_scores_through_append_merge_and_reopen() {
    for omitted in [false, true] {
        let dir = TempDir::new("knn-faiss-legacy-lifecycle");
        let before = super::boot_knn_binary_encoder::seed_historical(dir.path(), false);
        if omitted {
            omit_stored_engine(dir.path());
        }
        let node = boot(dir.path());
        assert_eq!(call(&node, "GET", "/legacy/_doc/doc.0", None).status, 200);
        assert_eq!(hits_now(&node), before);
        let original_segments = segments(&node);
        assert!(original_segments > 0);
        let mapping = call(&node, "GET", "/legacy/_mapping", None);
        assert_eq!(mapping.status, 200, "{}", mapping.text());
        let mapping: Value = serde_json::from_str(&mapping.text()).unwrap();
        let echo = call(
            &node,
            "PUT",
            "/legacy/_mapping",
            Some(&mapping["legacy"]["mappings"].to_string()),
        );
        assert_eq!(echo.status, 200, "{}", echo.text());
        let updated = call(
            &node,
            "PUT",
            "/legacy/_mapping",
            Some(r#"{"properties":{"label":{"type":"keyword"}}}"#),
        );
        assert_eq!(updated.status, 200, "{}", updated.text());
        for round in 0..8 {
            let source = serde_json::json!({"v":[100+round,0,0]});
            let wrote = call(
                &node,
                "PUT",
                &format!("/legacy/_doc/appended.{round}?refresh=true"),
                Some(&source.to_string()),
            );
            assert!(wrote.status < 300, "{}", wrote.text());
            assert_eq!(
                hits_now(&node),
                before,
                "append must not reinterpret the old graph"
            );
        }
        let merged_segments = segments(&node);
        assert!(
            merged_segments < original_segments.saturating_add(8),
            "eight published vector writes must have merged: {original_segments} -> {merged_segments}"
        );
        let count = call(&node, "GET", "/legacy/_count", None);
        assert_eq!(count.status, 200, "{}", count.text());
        assert_eq!(
            serde_json::from_str::<Value>(&count.text()).unwrap()["count"],
            48
        );
        let mapping = call(&node, "GET", "/legacy/_mapping", None);
        let mapping: Value = serde_json::from_str(&mapping.text()).unwrap();
        assert_eq!(
            mapping["legacy"]["mappings"]["properties"]["v"]["method"]
                .get("engine")
                .is_none(),
            omitted
        );
        if !omitted {
            assert_eq!(
                mapping["legacy"]["mappings"]["properties"]["v"]["method"]["engine"],
                "faiss"
            );
        }
        drop(node);
        let reopened = boot(dir.path());
        let got = call(&reopened, "GET", "/legacy/_doc/appended.7", None);
        assert_eq!(got.status, 200, "{}", got.text());
        let got: Value = serde_json::from_str(&got.text()).unwrap();
        assert_eq!(
            got["_source"]["v"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_f64().unwrap())
                .collect::<Vec<_>>(),
            [107.0, 0.0, 0.0]
        );
        assert_eq!(hits_now(&reopened), before);
        assert_eq!(segments(&reopened), merged_segments);
        // A new scalar field is exercised after the writer reloads its mapping.
        // Warm-writer propagation is a separately reproduced baseline limitation.
        let labelled = call(
            &reopened,
            "PUT",
            "/legacy/_doc/with-label?refresh=true",
            Some(r#"{"v":[108,0,0],"label":"appended"}"#),
        );
        assert!(labelled.status < 300, "{}", labelled.text());
        let got = call(&reopened, "GET", "/legacy/_doc/with-label", None);
        assert_eq!(got.status, 200, "{}", got.text());
        assert_eq!(
            serde_json::from_str::<Value>(&got.text()).unwrap()["_source"]["label"],
            "appended"
        );
        assert_eq!(hits_now(&reopened), before);
    }
}

fn call(node: &Node, method: &str, path: &str, body: Option<&str>) -> support::Reply {
    support::request(node.addr(), method, path, body.map(str::as_bytes))
}

#[test]
fn a_shared_component_cannot_grant_a_new_index_the_legacy_faiss_exception() {
    let dir = TempDir::new("knn-faiss-shared-template");
    let node = boot(dir.path());
    let component = r#"{"template":{"settings":{"index.knn":true},"mappings":{"properties":{"v":{"type":"knn_vector","dimension":3,"method":{"name":"hnsw","engine":"faiss"}}}}}}"#;
    let saved = call(
        &node,
        "PUT",
        "/_component_template/old-faiss",
        Some(component),
    );
    assert_eq!(saved.status, 200, "{}", saved.text());
    let template = r#"{"index_patterns":["inherited-*"],"composed_of":["old-faiss"]}"#;
    let saved = call(&node, "PUT", "/_index_template/old-faiss", Some(template));
    assert_eq!(saved.status, 200, "{}", saved.text());
    turn_faiss_hnsw_off(&node);
    let refused = call(&node, "PUT", "/inherited-1", None);
    assert_eq!(refused.status, 400, "{}", refused.text());
    assert!(refused.text().contains("native Faiss graph storage"));
    assert_eq!(call(&node, "HEAD", "/inherited-1", None).status, 404);
    // Refusing concrete creation must leave the reusable definition intact.
    let kept = call(&node, "GET", "/_component_template/old-faiss", None);
    assert_eq!(kept.status, 200, "{}", kept.text());
    let kept: Value = serde_json::from_str(&kept.text()).unwrap();
    assert_eq!(
        kept["component_templates"][0]["component_template"]["template"]["mappings"]["properties"]
            ["v"]["method"]["engine"],
        "faiss"
    );
}

/// Sets `serverless.knn.faiss_hnsw.enabled` false and waits until the node
/// follows it: a probe create of a faiss field refuses.
fn turn_faiss_hnsw_off(node: &Node) {
    let reply = call(
        node,
        "PUT",
        "/_cluster/settings",
        Some(r#"{"persistent":{"serverless.knn.faiss_hnsw.enabled":false}}"#),
    );
    assert_eq!(reply.status, 200, "{}", reply.text());
    let probe = r#"{"settings":{"index.knn":true},"mappings":{"properties":{"v":{"type":"knn_vector","dimension":3,"method":{"name":"hnsw","engine":"faiss"}}}}}"#;
    let started = std::time::Instant::now();
    while call(node, "PUT", "/probe-off", Some(probe)).status != 400 {
        assert!(started.elapsed() < std::time::Duration::from_secs(15));
        call(node, "DELETE", "/probe-off", None);
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[test]
fn a_stock_faiss_hnsw_mapping_is_admitted_by_default_and_refused_with_the_setting_off() {
    let dir = TempDir::new("faiss-default");
    let node = boot(dir.path());
    let body = r#"{"settings":{"index.knn":true},"mappings":{"properties":{"v":{"type":"knn_vector","dimension":3,"method":{"name":"hnsw","engine":"faiss","space_type":"l2","parameters":{"m":8,"ef_construction":64}}}}}}"#;
    let made = call(&node, "PUT", "/stock-faiss", Some(body));
    assert_eq!(made.status, 200, "{}", made.text());
    let got: Value =
        serde_json::from_str(&call(&node, "GET", "/stock-faiss/_mapping", None).text()).unwrap();
    assert_eq!(
        got["stock-faiss"]["mappings"]["properties"]["v"]["method"]["engine"],
        "faiss"
    );
    turn_faiss_hnsw_off(&node);
    let refused = call(&node, "PUT", "/stock-faiss-2", Some(body));
    assert_eq!(refused.status, 400, "{}", refused.text());
    // The index made while it was on still reads.
    assert_eq!(
        call(&node, "GET", "/stock-faiss/_mapping", None).status,
        200
    );
}
