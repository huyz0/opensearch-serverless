//! Byte HNSW controls are explicitly refused until their execution is qualified.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use super::boot_knn_query_controls::search;
use crate::support;
use oss_testkit::TempDir;
use serde_json::json;

// docs/specs/knn-hnsw-controls AC-2
#[test]
#[ignore = "slow"]
fn byte_vectors_keep_default_search_and_refuse_unqualified_query_controls() {
    for mapped in [false, true] {
        let index = if mapped { "byte-depth" } else { "byte" };
        let parameters = if mapped {
            json!({"ef_search":128})
        } else {
            json!({})
        };
        let dir = TempDir::new("knn-byte-controls");
        super::boot_knn_control_history::seed(
            dir.path(),
            index,
            true,
            Some(json!({"name":"hnsw","engine":"faiss","parameters":parameters})),
        );
        let node = super::boot_knn_control_history::reopen(dir.path(), index);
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
