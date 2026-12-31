//! docs/specs/knn-binary-encoder: public refusals and the historical codec.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::support;
use oss_blob::{BlobStore, FsStore};
use oss_meta::{DeleteMode, DescriptorStore, Target};
use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;
use serde_json::{Value, json};
use std::{borrow::Cow, sync::Arc};

const FIELD: &str = r#"{"type":"knn_vector","dimension":3,"method":{"engine":"faiss","name":"hnsw","parameters":{"encoder":{"name":"binary"}}}}"#;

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
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("config");
    start(&config).expect("starts")
}

pub(super) fn call(node: &Node, method: &str, path: &str, body: Option<&str>) -> support::Reply {
    support::request(node.addr(), method, path, body.map(str::as_bytes))
}

fn refused(reply: support::Reply, status: u16, kind: &str) {
    assert_eq!(reply.status, status, "{}", reply.text());
    let error: Value = serde_json::from_str(&reply.text()).expect("error json");
    assert_eq!(error["error"]["type"], kind, "{error}");
    assert!(
        reply
            .text()
            .contains("binary quantization is not supported"),
        "{}",
        reply.text()
    );
}

#[test]
fn public_creates_updates_and_resolved_templates_refuse_the_binary_encoder() {
    let dir = TempDir::new("knn-binary-refusal");
    let node = boot(dir.path());
    let mapping = format!(r#"{{"properties":{{"v":{FIELD}}}}}"#);
    refused(
        call(
            &node,
            "PUT",
            "/fresh",
            Some(&format!(r#"{{"mappings":{mapping}}}"#)),
        ),
        400,
        "mapper_parsing_exception",
    );
    assert_eq!(call(&node, "HEAD", "/fresh", None).status, 404);
    assert_eq!(call(&node, "PUT", "/empty", None).status, 200);
    refused(
        call(&node, "PUT", "/empty/_mapping", Some(&mapping)),
        501,
        "unsupported_mapping",
    );
    let component = format!(r#"{{"template":{{"mappings":{mapping}}}}}"#);
    assert_eq!(
        call(
            &node,
            "PUT",
            "/_component_template/binary",
            Some(&component)
        )
        .status,
        200
    );
    let template = r#"{"index_patterns":["inherited-*"],"composed_of":["binary"]}"#;
    assert_eq!(
        call(&node, "PUT", "/_index_template/binary", Some(template)).status,
        200
    );
    refused(
        call(&node, "PUT", "/inherited-1", None),
        400,
        "mapper_parsing_exception",
    );
    assert_eq!(call(&node, "HEAD", "/inherited-1", None).status, 404);
    let dynamic = format!(
        r#"{{"mappings":{{"dynamic_templates":[{{"vectors":{{"match":"v*","mapping":{FIELD}}}}}]}}}}"#
    );
    refused(
        call(&node, "PUT", "/dynamic", Some(&dynamic)),
        400,
        "mapper_parsing_exception",
    );
    let flat = mapping.replace("binary", "flat");
    let admitted = call(
        &node,
        "PUT",
        "/flat-admitted",
        Some(&format!(r#"{{"mappings":{flat}}}"#)),
    );
    assert_eq!(admitted.status, 200, "{}", admitted.text());
    let off = call(
        &node,
        "PUT",
        "/_cluster/settings",
        Some(r#"{"persistent":{"serverless.knn.faiss_hnsw.enabled":false}}"#),
    );
    assert_eq!(off.status, 200, "{}", off.text());
    let started = std::time::Instant::now();
    while call(
        &node,
        "PUT",
        "/flat",
        Some(&format!(r#"{{"mappings":{flat}}}"#)),
    )
    .status
        != 400
    {
        assert!(started.elapsed() < std::time::Duration::from_secs(15));
        call(&node, "DELETE", "/flat", None);
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let refused_flat = call(
        &node,
        "PUT",
        "/flat",
        Some(&format!(r#"{{"mappings":{flat}}}"#)),
    );
    assert_eq!(refused_flat.status, 400, "{}", refused_flat.text());
    assert!(refused_flat.text().contains("native Faiss graph storage"));
    assert_eq!(call(&node, "HEAD", "/flat", None).status, 404);
}

fn hits(node: &Node, phase: &str) -> Value {
    let mut reply = call(
        node,
        "POST",
        "/legacy/_search",
        Some(r#"{"size":10,"query":{"knn":{"v":{"vector":[0,0,0],"k":10}}}}"#),
    );
    for _ in 0..300 {
        if reply.status != 503 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        reply = call(
            node,
            "POST",
            "/legacy/_search",
            Some(r#"{"size":10,"query":{"knn":{"v":{"vector":[0,0,0],"k":10}}}}"#),
        );
    }
    assert_eq!(reply.status, 200, "{phase}: {}", reply.text());
    let body: Value = serde_json::from_str(&reply.text()).expect("json");
    body["hits"]["hits"].clone()
}

/// Reconstruct the old accepted label over the same public writer's float
/// HNSW files. Only the descriptor label changes; the segment bytes do not.
pub(super) fn seed_historical(root: &std::path::Path, binary: bool) -> Value {
    let root_text = root.display().to_string();
    let register = oss_node::boot::persisted::register(|key| match key {
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root_text.clone()),
        _ => None,
    })
    .expect("settings register");
    register
        .update(
            &[("serverless.lease.ttl_millis", Some("3000"))],
            &mut vec![0u8; 6 * oss_format::MAX_CLUSTER_SETTINGS_BYTES],
        )
        .expect("short test lease, before the first node starts");
    let node = boot(root);
    let mut native: Value = serde_json::from_str(FIELD).expect("field");
    native["method"]["engine"] = json!("lucene");
    native["method"]["parameters"]
        .as_object_mut()
        .expect("parameters")
        .remove("encoder");
    let field = native.to_string();
    let mapping = format!(r#"{{"mappings":{{"properties":{{"v":{field}}}}}}}"#);
    assert_eq!(call(&node, "PUT", "/legacy", Some(&mapping)).status, 200);
    let mut body = String::new();
    for i in 0..40 {
        body.push_str(&format!(
            "{{\"index\":{{\"_id\":\"doc.{i}\"}}}}\n{{\"v\":[{i},0,0]}}\n"
        ));
    }
    let bulk = call(&node, "POST", "/legacy/_bulk?refresh=true", Some(&body));
    assert_eq!(bulk.status, 200, "{}", bulk.text());
    assert!(bulk.text().contains("\"errors\":false"), "{}", bulk.text());
    let before = hits(&node, "initial flat publication");
    drop(node);

    let store = Arc::new(FsStore::new(root).expect("store")) as Arc<dyn BlobStore>;
    let descriptors =
        DescriptorStore::new(store, "", DeleteMode::Conditional).expect("descriptors");
    let mut buf = vec![0u8; 1 << 16];
    let held = descriptors.resolve("legacy", &mut buf).expect("descriptor");
    let Target::Index(mut record) = held.target else {
        panic!("legacy index")
    };
    let mut mapping: Value =
        serde_json::from_str(record.mapping.as_deref().expect("mapping")).expect("mapping json");
    // Reconstruct the historical Faiss label over unchanged native float
    // files. A new public Faiss create deliberately refuses that contract.
    let historical = if binary {
        FIELD.to_owned()
    } else {
        FIELD.replace("binary", "flat")
    };
    mapping["properties"]["v"] = serde_json::from_str(&historical).expect("historical field");
    record.mapping = Some(Cow::Owned(mapping.to_string()));
    assert!(
        descriptors
            .update(
                oss_meta::HeldAt::unsealed(held.generation),
                &record,
                &mut vec![0u8; 1 << 16]
            )
            .expect("historical descriptor")
            .is_some()
    );
    before
}

fn train_historical(node: &Node) {
    let request = r#"{"training_index":"legacy","training_field":"v","dimension":3,"method":{"name":"ivf","engine":"faiss","space_type":"l2","parameters":{"nlist":4,"nprobes":2}}}"#;
    let trained = call(
        node,
        "POST",
        "/_plugins/_knn/models/historical/_train",
        Some(request),
    );
    assert_eq!(trained.status, 200, "{}", trained.text());
    for _ in 0..300 {
        let model = call(node, "GET", "/_plugins/_knn/models/historical", None);
        assert_eq!(model.status, 200, "{}", model.text());
        let body: Value = serde_json::from_str(&model.text()).expect("model json");
        if body["state"] == "created" {
            assert_eq!(
                call(node, "DELETE", "/_plugins/_knn/models/historical", None).status,
                200
            );
            return;
        }
        assert_eq!(body["state"], "training", "{body}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    panic!("historical input did not train within six seconds");
}

fn recover(root: &std::path::Path) -> Node {
    let node = boot(root);
    // Realtime GET opens the writer's saved shard after restart. Search
    // alone currently stays behind even for the unchanged flat baseline.
    let got = call(&node, "GET", "/legacy/_doc/doc.0", None);
    assert_eq!(got.status, 200, "{}", got.text());
    node
}

#[test]
#[ignore = "slow"]
fn historical_float_segments_keep_their_scores_source_and_write_format_after_reopen() {
    let dir = TempDir::new("knn-binary-history");
    let before = seed_historical(dir.path(), true);
    let node = recover(dir.path());
    assert_eq!(
        hits(&node, "first reopen with historical descriptor"),
        before
    );
    train_historical(&node);
    assert_eq!(before[0]["_score"], 1.0);
    assert_eq!(
        before[0]["_source"]["v"]
            .as_array()
            .expect("vector source")
            .iter()
            .map(|v| v.as_f64().expect("component"))
            .collect::<Vec<_>>(),
        [0.0, 0.0, 0.0]
    );
    let update = r#"{"properties":{"label":{"type":"keyword"}}}"#;
    let updated = call(&node, "PUT", "/legacy/_mapping", Some(update));
    assert_eq!(updated.status, 200, "{}", updated.text());
    assert_eq!(hits(&node, "after unrelated mapping update"), before);
    drop(node);
    let node = recover(dir.path());
    assert_eq!(hits(&node, "second historical reopen"), before);
    let wrote = call(
        &node,
        "PUT",
        "/legacy/_doc/appended?refresh=true",
        Some(r#"{"v":[0.5,0,0],"label":"new"}"#),
    );
    assert!(wrote.status < 300, "{} {}", wrote.status, wrote.text());
    let after = hits(&node, "appended publication");
    let appended = after
        .as_array()
        .expect("hits")
        .iter()
        .find(|hit| hit["_id"] == "appended")
        .expect("new document");
    assert_eq!(appended["_score"], json!(0.8));
    assert_eq!(appended["_source"]["label"], "new");
    assert_eq!(
        appended["_source"]["v"]
            .as_array()
            .expect("vector source")
            .iter()
            .map(|v| v.as_f64().expect("component"))
            .collect::<Vec<_>>(),
        [0.5, 0.0, 0.0]
    );
    let mapping = call(&node, "GET", "/legacy/_mapping", None);
    assert!(
        mapping.text().contains(r#""name":"binary""#),
        "{}",
        mapping.text()
    );
    drop(node);
    assert_eq!(
        hits(&recover(dir.path()), "final reopen after append"),
        after
    );
}

#[test]
#[ignore = "slow"]
fn flat_hnsw_baseline_searches_after_realtime_get_recovers_its_writer() {
    let dir = TempDir::new("knn-flat-reopen-baseline");
    let before = seed_historical(dir.path(), false);
    let node = recover(dir.path());
    assert_eq!(hits(&node, "flat baseline reopen"), before);
}
