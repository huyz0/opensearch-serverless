//! Legacy Faiss labels keep their stored graph and refuse native Faiss tuning.
#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
use crate::{
    boot_knn_query_controls::{boot, call},
    support,
};
use oss_testkit::TempDir;
use serde_json::{Value, json};

// docs/specs/knn-hnsw-controls AC-1, AC-2
#[test]
#[ignore = "slow"]
fn faiss_label_refuses_controls_and_explain_rescore_without_changing_plain_search() {
    let dir = TempDir::new("legacy-faiss-controls");
    let node = boot(dir.path());
    for (index, mapped, method) in [
        (
            "plain",
            false,
            Some(json!({"engine":"faiss","name":"hnsw"})),
        ),
        (
            "mapped",
            true,
            Some(json!({"engine":"faiss","name":"hnsw","parameters":{"ef_search":100}})),
        ),
        ("implicit-method", false, None),
        ("implicit-engine", false, Some(json!({"name":"hnsw"}))),
    ] {
        let mut field = json!({"type":"knn_vector","dimension":8});
        if let Some(method) = method {
            field["method"] = method;
        }
        call(
            &node,
            "PUT",
            &format!("/{index}"),
            &json!({"settings":{"index.knn":true},"mappings":{"properties":{"v":field}}}),
        );
        let echoed = support::request(node.addr(), "GET", &format!("/{index}/_mapping"), None);
        assert_eq!(echoed.status, 200, "{}", echoed.text());
        let mapping: Value = serde_json::from_str(&echoed.text()).unwrap();
        if index == "implicit-engine" {
            assert_eq!(
                mapping[index]["mappings"]["properties"]["v"]["method"]["engine"], "faiss",
                "omitted engine must not become a Lucene opt-in"
            );
        }
        if index == "implicit-method" {
            assert!(
                mapping[index]["mappings"]["properties"]["v"]
                    .get("method")
                    .is_none()
            );
        }
        let doc = json!({"v":[0,0,0,0,0,0,0,0]}).to_string();
        let wrote = support::request(
            node.addr(),
            "PUT",
            &format!("/{index}/_doc/0?refresh=true"),
            Some(doc.as_bytes()),
        );
        assert_eq!(wrote.status, 201, "{}", wrote.text());
        for options in [
            json!({}),
            json!({"method_parameters":{"ef_search":100}}),
            json!({"rescore":true}),
            json!({"rescore":false}),
            json!({"rescore":{}}),
            json!({"rescore":{"oversample_factor":2}}),
        ] {
            for explain in [false, true] {
                let mut vector = json!({"vector":[0,0,0,0,0,0,0,0],"k":1});
                vector
                    .as_object_mut()
                    .unwrap()
                    .extend(options.as_object().unwrap().clone());
                let body = json!({"explain":explain,"query":{"knn":{"v":vector}}});
                let reply = support::request(
                    node.addr(),
                    "POST",
                    &format!("/{index}/_search"),
                    Some(body.to_string().as_bytes()),
                );
                if mapped || !options.as_object().unwrap().is_empty() {
                    assert_eq!(reply.status, 400, "{body}: {}", reply.text());
                    assert!(
                        reply
                            .text()
                            .contains("require explicit [lucene] full-float storage"),
                        "{}",
                        reply.text()
                    );
                } else if index == "implicit-method" && explain {
                    // Preserve the historical implicit reader engine's explanation refusal.
                    assert_eq!(reply.status, 400, "{}", reply.text());
                    assert!(
                        reply
                            .text()
                            .contains("explain of a range or other points query"),
                        "{}",
                        reply.text()
                    );
                } else {
                    assert_eq!(reply.status, 200, "{}", reply.text());
                    let result: Value = serde_json::from_str(&reply.text()).unwrap();
                    assert_eq!(result["hits"]["hits"][0]["_id"], "0");
                    assert_eq!(result["hits"]["hits"][0]["_score"], 1.0);
                }
            }
        }
    }
}
