//! docs/specs/knn-plugin-api AC-36: a booted node trains a model, makes an
//! index map a field to it, writes and searches it, and refuses to delete
//! the model while the index exists.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::support;

use std::time::{Duration, Instant};

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;

fn boot(root: &std::path::Path) -> Node {
    let root = root.display().to_string();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                "OSS_KNN" => "true",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

fn call(node: &Node, method: &str, target: &str, body: Option<&str>) -> support::Reply {
    support::request(node.addr(), method, target, body.map(str::as_bytes))
}

/// The vector of document `i`: spread over the cube, one distinct point each.
fn vector(i: u32) -> [f64; 3] {
    let f = |n: u32| {
        let r = i32::try_from(i.wrapping_mul(n) % 200).unwrap_or(0);
        f64::from(r.saturating_sub(100)) / 100.0
    };
    [f(37), f(91), f(53)]
}

fn bulk(node: &Node, index: &str, docs: u32) {
    let mut body = String::new();
    for i in 0..docs {
        let [a, b, c] = vector(i);
        body.push_str(&format!(
            "{{\"index\":{{\"_id\":\"{i}\"}}}}\n{{\"v\":[{a},{b},{c}]}}\n"
        ));
    }
    let r = call(
        node,
        "POST",
        &format!("/{index}/_bulk?refresh=true"),
        Some(&body),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
}

fn search(node: &Node, index: &str, params: &str) -> support::Reply {
    let [a, b, c] = vector(0);
    let body = format!(
        r#"{{"size":3,"_source":false,"query":{{"knn":{{"v":{{"vector":[{a},{b},{c}],"k":3{params}}}}}}}}}"#
    );
    call(node, "POST", &format!("/{index}/_search"), Some(&body))
}

// AC-36
#[test]
fn a_model_mapped_index_is_written_searched_and_pins_its_model() {
    let dir = TempDir::new("boot-knn-model-fields");
    let node = boot(dir.path());
    let plain = r#"{"mappings":{"properties":{"v":{"type":"knn_vector","dimension":3,"method":{"name":"hnsw","engine":"lucene","space_type":"l2"}}}}}"#;
    assert_eq!(call(&node, "PUT", "/train", Some(plain)).status, 200);
    bulk(&node, "train", 200);
    let train = r#"{"training_index":"train","training_field":"v","dimension":3,"method":{"name":"ivf","engine":"faiss","space_type":"l2","parameters":{"nlist":4,"nprobes":2}}}"#;
    let started = call(
        &node,
        "POST",
        "/_plugins/_knn/models/bkmf-m1/_train",
        Some(train),
    );
    assert_eq!(started.status, 200, "{}", started.text());
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        let m = call(&node, "GET", "/_plugins/_knn/models/bkmf-m1", None).text();
        if m.contains("\"state\":\"created\"") {
            break;
        }
        assert!(!m.contains("\"state\":\"failed\""), "{m}");
        assert!(Instant::now() < until, "model not created: {m}");
        std::thread::sleep(Duration::from_millis(100));
    }

    let mapped = r#"{"mappings":{"properties":{"v":{"type":"knn_vector","model_id":"bkmf-m1"}}}}"#;
    let made = call(&node, "PUT", "/mi", Some(mapped));
    assert_eq!(made.status, 200, "{}", made.text());
    let mapping = call(&node, "GET", "/mi/_mapping", None).text();
    assert!(mapping.contains(r#""model_id":"bkmf-m1""#), "{mapping}");
    bulk(&node, "mi", 40);

    // docs/specs/knn-hnsw-controls AC-2: codec reranking is not a query switch.
    for rescore in [
        serde_json::json!(true),
        serde_json::json!(false),
        serde_json::json!({"oversample_factor":2}),
    ] {
        let body =
            serde_json::json!({"query":{"knn":{"v":{"vector":vector(0),"k":3,"rescore":rescore}}}})
                .to_string();
        let refused = call(&node, "POST", "/mi/_search", Some(&body));
        assert_eq!(refused.status, 400, "{}", refused.text());
        assert!(
            refused
                .text()
                .contains("model codec reranking and radial traversal are not query-controlled"),
            "{}",
            refused.text()
        );
    }

    let top = search(&node, "mi", "");
    assert_eq!(top.status, 200, "{}", top.text());
    let body: serde_json::Value = serde_json::from_str(&top.text()).expect("json");
    assert_eq!(body["hits"]["hits"][0]["_id"], "0", "{body}");
    assert_eq!(body["hits"]["hits"][0]["_score"], 1.0, "{body}");
    let all = search(&node, "mi", r#","method_parameters":{"nprobes":4}"#);
    assert_eq!(all.status, 200, "{}", all.text());
    let efs = search(&node, "mi", r#","method_parameters":{"ef_search":4}"#);
    assert_eq!(efs.status, 400, "{}", efs.text());
    assert!(
        efs.text().contains("Unknown parameter 'ef_search' found"),
        "{}",
        efs.text()
    );

    // An index may name a model that is not stored, as the stock plugin lets it.
    let missing =
        r#"{"mappings":{"properties":{"v":{"type":"knn_vector","model_id":"bkmf-nope"}}}}"#;
    assert_eq!(call(&node, "PUT", "/mi2", Some(missing)).status, 200);

    // Put-mapping adds a model field and records its reference, so the model is pinned by it too.
    assert_eq!(
        call(
            &node,
            "PUT",
            "/mi3",
            Some(r#"{"mappings":{"properties":{"t":{"type":"keyword"}}}}"#)
        )
        .status,
        200
    );
    let added = call(
        &node,
        "PUT",
        "/mi3/_mapping",
        Some(r#"{"properties":{"v":{"type":"knn_vector","model_id":"bkmf-m1"}}}"#),
    );
    assert_eq!(added.status, 200, "{}", added.text());
    let shown = call(&node, "GET", "/mi3/_mapping", None).text();
    assert!(shown.contains(r#""model_id":"bkmf-m1""#), "{shown}");
    assert_eq!(call(&node, "DELETE", "/mi", None).status, 200);
    let pinned = call(&node, "DELETE", "/_plugins/_knn/models/bkmf-m1", None);
    assert_eq!(pinned.status, 409, "{}", pinned.text());
    assert!(pinned.text().contains("mi3"), "{}", pinned.text());
    assert_eq!(call(&node, "DELETE", "/mi3", None).status, 200);
    let mapped = r#"{"mappings":{"properties":{"v":{"type":"knn_vector","model_id":"bkmf-m1"}}}}"#;
    assert_eq!(call(&node, "PUT", "/mi", Some(mapped)).status, 200);
    bulk(&node, "mi", 40);

    let in_use = call(&node, "DELETE", "/_plugins/_knn/models/bkmf-m1", None);
    assert_eq!(in_use.status, 409, "{}", in_use.text());
    assert!(
        in_use.text().contains("delete_model_exception"),
        "{}",
        in_use.text()
    );
    assert_eq!(call(&node, "DELETE", "/mi", None).status, 200);
    let freed = call(&node, "DELETE", "/_plugins/_knn/models/bkmf-m1", None);
    assert_eq!(freed.status, 200, "{}", freed.text());
}
