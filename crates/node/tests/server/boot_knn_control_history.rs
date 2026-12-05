//! Reconstruct old mapping labels over files written by the native Lucene path.
#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use super::boot_knn_query_controls::{boot, call};
use crate::support;
use oss_blob::{BlobStore, FsStore};
use oss_meta::{DeleteMode, DescriptorStore, Target};
use serde_json::{Value, json};
use std::{borrow::Cow, path::Path, sync::Arc};

/// Seed native files through HTTP, then reconstruct an existing descriptor
/// while stopped. This fixture never claims stock native Faiss interoperability.
pub(super) fn seed(root: &Path, index: &str, byte: bool, method: Option<Value>) {
    let node = boot(root);
    let mut field = json!({"type":"knn_vector","dimension":8,
        "method":{"name":"hnsw","engine":"lucene"}});
    if byte {
        field["data_type"] = json!("byte");
    }
    call(
        &node,
        "PUT",
        &format!("/{index}"),
        &json!({"settings":{"index.knn":true},"mappings":{"properties":{"v":field}}}),
    );
    let wrote = support::request(
        node.addr(),
        "PUT",
        &format!("/{index}/_doc/0?refresh=true"),
        Some(b"{\"v\":[0,0,0,0,0,0,0,0]}"),
    );
    assert_eq!(wrote.status, 201, "{}", wrote.text());
    let found = call(
        &node,
        "POST",
        &format!("/{index}/_search"),
        &json!({"size":1,"query":{"knn":{"v":{"vector":[0,0,0,0,0,0,0,0],"k":1}}}}),
    );
    assert_eq!(found["hits"]["hits"][0]["_id"], "0");
    assert_eq!(found["hits"]["hits"][0]["_score"], 1.0);
    drop(node);
    let store = Arc::new(FsStore::new(root).unwrap()) as Arc<dyn BlobStore>;
    let descriptors = DescriptorStore::new(store, "", DeleteMode::Conditional).unwrap();
    let mut buf = vec![0; 1 << 16];
    let held = descriptors.resolve(index, &mut buf).unwrap();
    let Target::Index(mut record) = held.target else {
        panic!("seeded index")
    };
    let mut mapping: Value = serde_json::from_str(record.mapping.as_deref().unwrap()).unwrap();
    match method {
        Some(method) => mapping["properties"]["v"]["method"] = method,
        None => {
            mapping["properties"]["v"]
                .as_object_mut()
                .unwrap()
                .remove("method");
        }
    }
    record.mapping = Some(Cow::Owned(mapping.to_string()));
    assert!(
        descriptors
            .update(&record, held.generation, &mut vec![0; 1 << 16])
            .unwrap()
            .is_some()
    );
}

/// As the existing flat reopen fixture, recover the saved writer through
/// realtime GET before qualifying search; search alone currently stays behind.
pub(super) fn reopen(root: &Path, index: &str) -> oss_node::boot::Node {
    let node = boot(root);
    let got = support::request(node.addr(), "GET", &format!("/{index}/_doc/0"), None);
    assert_eq!(got.status, 200, "{}", got.text());
    let source: Value = serde_json::from_str(&got.text()).unwrap();
    assert_eq!(source["_id"], "0");
    assert_eq!(source["_source"]["v"].as_array().unwrap().len(), 8);
    assert!(
        source["_source"]["v"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v.as_f64() == Some(0.0))
    );
    node
}
