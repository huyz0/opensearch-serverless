//! Byte HNSW controls are explicitly refused until their execution is qualified.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use super::boot_knn_query_controls::{boot, call, search};
use crate::support;
use oss_testkit::TempDir;
use serde_json::json;

// docs/specs/knn-hnsw-controls AC-2
#[test]
#[ignore = "slow"]
fn byte_vectors_keep_default_search_and_refuse_unqualified_query_controls() {
    let dir = TempDir::new("knn-byte-controls");
    let node = boot(dir.path());
    for mapped in [false, true] {
        let index = if mapped { "byte-depth" } else { "byte" };
        let parameters = if mapped {
            json!({"ef_search":128})
        } else {
            json!({})
        };
        call(
            &node,
            "PUT",
            &format!("/{index}"),
            &json!({"mappings":{"properties":{"v":{
                "type":"knn_vector","dimension":8,"data_type":"byte",
                "method":{"name":"hnsw","engine":"faiss","parameters":parameters}
            }}}}),
        );
        let wrote = support::request(
            node.addr(),
            "POST",
            &format!("/{index}/_bulk?refresh=true"),
            Some(b"{\"index\":{\"_id\":\"0\"}}\n{\"v\":[1,1,1,1,1,1,1,1]}\n"),
        );
        assert_eq!(wrote.status, 200, "{}", wrote.text());
        assert!(
            wrote.text().contains("\"errors\":false"),
            "{}",
            wrote.text()
        );
        if !mapped {
            assert_eq!(search(&node, &[0.0; 8], index, 1, json!({})), vec![0]);
        }
        let options = if mapped {
            vec![json!({})]
        } else {
            vec![
                json!({"method_parameters":{"ef_search":128}}),
                json!({"rescore":false}),
                json!({"rescore":true}),
                json!({"rescore":{}}),
            ]
        };
        for controls in options {
            let target = [0.0; 8];
            let mut query = json!({"vector":target,"k":1});
            query
                .as_object_mut()
                .unwrap()
                .extend(controls.as_object().unwrap().clone());
            let body = json!({"query":{"knn":{"v":query}}}).to_string();
            let reply = support::request(
                node.addr(),
                "POST",
                &format!("/{index}/_search"),
                Some(body.as_bytes()),
            );
            assert_eq!(reply.status, 400, "{}", reply.text());
            assert!(
                reply.text().contains("query controls over byte vectors"),
                "{}",
                reply.text()
            );
            assert!(
                reply.text().contains("illegal_argument_exception"),
                "{}",
                reply.text()
            );
        }
    }
}
