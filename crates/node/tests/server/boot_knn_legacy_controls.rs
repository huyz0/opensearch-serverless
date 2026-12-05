//! Legacy Faiss labels keep their stored graph and refuse native Faiss tuning.
#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
use super::boot_knn_query_controls::{boot, call};
use crate::support;
use oss_testkit::TempDir;
use serde_json::{Value, json};

// docs/specs/knn-hnsw-controls AC-1, AC-2
#[test]
#[ignore = "slow"]
fn faiss_label_refuses_controls_and_explain_rescore_without_changing_plain_search() {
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
        let dir = TempDir::new("legacy-faiss-controls");
        super::boot_knn_control_history::seed(dir.path(), index, false, method);
        let node = super::boot_knn_control_history::reopen(dir.path(), index);
        let echoed = support::request(node.addr(), "GET", &format!("/{index}/_mapping"), None);
        assert_eq!(echoed.status, 200, "{}", echoed.text());
        let mapping: Value = serde_json::from_str(&echoed.text()).unwrap();
        if index == "implicit-engine" {
            assert!(
                mapping[index]["mappings"]["properties"]["v"]["method"]
                    .get("engine")
                    .is_none(),
                "genuine stored omission must survive without becoming a Lucene opt-in"
            );
        }
        if index == "implicit-method" {
            assert!(
                mapping[index]["mappings"]["properties"]["v"]
                    .get("method")
                    .is_none()
            );
        }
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
                } else if matches!(index, "implicit-method" | "implicit-engine") && explain {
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

// docs/specs/knn-hnsw-controls AC-2
#[test]
#[ignore = "slow"]
fn legacy_and_default_radial_depth_controls_are_refused() {
    let target = [0.0_f32; 8];
    for (index, field) in [
        (
            "radial-faiss",
            json!({"type":"knn_vector","dimension":8,"method":{"engine":"faiss","name":"hnsw"}}),
        ),
        ("radial-default", json!({"type":"knn_vector","dimension":8})),
    ] {
        let radial_dir = TempDir::new("knn-radial-controls");
        if let Some(method) = field.get("method") {
            super::boot_knn_control_history::seed(
                radial_dir.path(),
                index,
                false,
                Some(method.clone()),
            );
        }
        let node = if index == "radial-faiss" {
            super::boot_knn_control_history::reopen(radial_dir.path(), index)
        } else {
            boot(radial_dir.path())
        };
        if index == "radial-default" {
            call(
                &node,
                "PUT",
                &format!("/{index}"),
                &json!({"settings":{"index.knn":true},"mappings":{"properties":{"v":field}}}),
            );
        }
        let query = json!({"query":{"knn":{"v":{"vector":target,"min_score":0.1,"method_parameters":{"ef_search":10}}}}});
        let refused = support::request(
            node.addr(),
            "POST",
            &format!("/{index}/_search"),
            Some(query.to_string().as_bytes()),
        );
        assert_eq!(refused.status, 400, "{}", refused.text());
        assert!(
            refused.text().contains(if index == "radial-faiss" {
                "Lucene-backed radial query has no search-depth control"
            } else {
                "Unknown parameter 'ef_search' found"
            }),
            "{}",
            refused.text()
        );
    }
}
