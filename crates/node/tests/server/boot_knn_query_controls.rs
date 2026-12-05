//! Query effort through the public REST API, against independent L2 truth.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::support;
use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;
use serde_json::{Value, json};

pub(super) fn boot(root: &std::path::Path) -> Node {
    let root = root.display().to_string();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "effort",
                "OSS_KNN" | "OSS_NESTED" => "true",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("config");
    start(&config).expect("starts")
}

pub(super) fn call(node: &Node, method: &str, path: &str, body: &Value) -> Value {
    let reply = support::request(node.addr(), method, path, Some(body.to_string().as_bytes()));
    assert_eq!(reply.status, 200, "{}", reply.text());
    serde_json::from_str(&reply.text()).expect("json")
}

fn vectors(count: usize) -> Vec<[f32; 8]> {
    let mut state = 0x1234_5678_u32;
    (0..count)
        .map(|_| {
            std::array::from_fn(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                f32::from(u16::try_from(state >> 16).expect("upper bits")) / 65536.0
            })
        })
        .collect()
}

pub(super) fn search(
    node: &Node,
    target: &[f32; 8],
    index: &str,
    k: usize,
    controls: Value,
) -> Vec<usize> {
    search_field(node, target, index, k, controls, ("v", None, None))
}

fn scored_search(
    node: &Node,
    target: &[f32; 8],
    index: &str,
    k: usize,
    controls: Value,
) -> Vec<usize> {
    search_field(node, target, index, k, controls, ("v", None, Some(true)))
}

fn search_field(
    node: &Node,
    target: &[f32; 8],
    index: &str,
    k: usize,
    controls: Value,
    scope: (&str, Option<&str>, Option<bool>),
) -> Vec<usize> {
    let (field, nested, check_scores) = scope;
    let mut vector = json!({"vector": target, "k": k});
    vector
        .as_object_mut()
        .expect("query")
        .extend(controls.as_object().expect("controls").clone());
    let mut fields = serde_json::Map::new();
    fields.insert(field.to_owned(), vector);
    let mut query = json!({"knn": fields});
    if let Some(path) = nested {
        query = json!({"nested": {"path": path, "score_mode": "max", "query": query}});
    }
    let body = call(
        node,
        "POST",
        &format!("/{index}/_search"),
        &json!({
            "size": k, "_source": false, "query": query
        }),
    );
    let hits = body["hits"]["hits"].as_array().expect("hits");
    assert_eq!(
        hits.len(),
        k,
        "candidate depth must not become final k: {body}"
    );
    if let Some(best_child) = check_scores {
        let oracle = vectors(1536);
        for hit in hits {
            let id: usize = hit["_id"].as_str().expect("id").parse().expect("number");
            let candidates = oracle
                .chunks_exact(if nested.is_some() { 16 } else { 1 })
                .nth(id)
                .expect("fixture parent or row");
            let distance = candidates
                .iter()
                .map(|vector| {
                    target
                        .iter()
                        .zip(vector)
                        .map(|(a, b)| (a - b).powi(2))
                        .sum::<f32>()
                })
                .min_by(f32::total_cmp)
                .expect("vector");
            let expected = f64::from(1.0 / (1.0 + distance));
            let actual = hit["_score"].as_f64().expect("score");
            if best_child {
                assert!(
                    (actual - expected).abs() < 0.000002,
                    "full-float exact best-child L2 score: {actual} vs {expected}"
                );
            } else {
                assert!(
                    candidates.iter().any(|v| {
                        let distance: f32 =
                            target.iter().zip(v).map(|(a, b)| (a - b).powi(2)).sum();
                        (actual - f64::from(1.0 / (1.0 + distance))).abs() < 0.000002
                    }),
                    "shallow result must carry an exact score of a visited child: {actual}"
                );
            }
        }
    }
    hits.iter()
        .map(|hit| hit["_id"].as_str().expect("id").parse().expect("number"))
        .collect()
}

#[test]
#[ignore = "slow"]
fn greater_search_effort_changes_recall_without_changing_final_k() {
    let dir = TempDir::new("knn-query-effort");
    let node = boot(dir.path());
    let vectors = vectors(1536);
    let mut bulk = String::new();
    for (id, vector) in vectors.iter().enumerate() {
        bulk.push_str(&json!({"index": {"_id": id.to_string()}}).to_string());
        bulk.push('\n');
        bulk.push_str(&json!({"v": vector}).to_string());
        bulk.push('\n');
    }
    let engine = "lucene";
    let index = format!("effort-{engine}");
    let parameters = json!({"m": 2, "ef_construction": 4});
    call(
        &node,
        "PUT",
        &format!("/{index}"),
        &json!({
            "settings": {"index.knn": true},
            "mappings": {"properties": {"v": {"type": "knn_vector", "dimension": 8,
                "method": {"engine": engine, "name": "hnsw", "space_type": "l2", "parameters": parameters}}}}
        }),
    );
    let wrote = support::request(
        node.addr(),
        "POST",
        &format!("/{index}/_bulk?refresh=true"),
        Some(bulk.as_bytes()),
    );
    assert_eq!(wrote.status, 200, "{}", wrote.text());
    let body: Value = serde_json::from_str(&wrote.text()).expect("bulk json");
    assert_eq!(body["errors"], false, "{body}");
    let (mut improved, mut rescored, mut boolean_default) = (false, false, false);
    for target in vectors.iter().step_by(191).take(8) {
        let mut truth: Vec<_> = vectors
            .iter()
            .enumerate()
            .map(|(id, vector)| {
                let distance: f32 = target
                    .iter()
                    .zip(vector)
                    .map(|(a, b)| (a - b).powi(2))
                    .sum();
                (id, distance)
            })
            .collect();
        truth.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
        let exact: Vec<_> = truth.iter().take(10).map(|(id, _)| *id).collect();
        let shallow = scored_search(
            &node,
            target,
            &index,
            10,
            json!({"method_parameters": {"ef_search": 10}}),
        );
        let deep_options = json!({"method_parameters": {"ef_search": 2048}});
        let deep = scored_search(&node, target, &index, 10, deep_options);
        assert_eq!(
            deep, exact,
            "explicit query or mapping depth reaches exact truth"
        );
        improved |= shallow != exact;
        let disabled = scored_search(
            &node,
            target,
            &index,
            10,
            json!({"method_parameters": {"ef_search": 10}, "rescore": false}),
        );
        assert_eq!(disabled, shallow);
        let enabled = scored_search(
            &node,
            target,
            &index,
            10,
            json!({"method_parameters": {"ef_search": 10}, "rescore": true}),
        );
        rescored |= enabled != shallow;
        let explicit_one = scored_search(
            &node,
            target,
            &index,
            100,
            json!({"method_parameters": {"ef_search": 100}, "rescore": {}}),
        );
        let stock_default = scored_search(
            &node,
            target,
            &index,
            100,
            json!({"method_parameters": {"ef_search": 100}, "rescore": true}),
        );
        boolean_default |= stock_default != explicit_one;
        let exact_twenty: Vec<_> = truth.iter().take(20).map(|(id, _)| *id).collect();
        let oversampled = scored_search(
            &node,
            target,
            &index,
            20,
            json!({"method_parameters": {"ef_search": 20}, "rescore": {"oversample_factor": 100}}),
        );
        assert_eq!(
            oversampled, exact_twenty,
            "explicit rescore changes first-pass depth"
        );
    }
    assert!(
        improved,
        "{engine}: the corpus must distinguish shallow from deep graph search"
    );
    assert!(
        boolean_default,
        "rescore true must use its dimension-based factor"
    );
    assert!(
        rescored,
        "{engine}: enabling rescoring must change search effort"
    );
}

#[test]
#[ignore = "slow"]
fn filtered_and_nested_hnsw_queries_apply_depth_and_keep_final_k() {
    let dir = TempDir::new("knn-filtered-nested-effort");
    let node = boot(dir.path());
    let vectors = vectors(1536);
    let field = json!({"type": "knn_vector", "dimension": 8,
        "method": {"engine": "lucene", "name": "hnsw", "parameters": {"m": 2, "ef_construction": 4}}});
    call(
        &node,
        "PUT",
        "/filtered",
        &json!({"settings": {"index.knn": true},
        "mappings": {"properties": {"v": field, "bucket": {"type": "keyword"}}}}),
    );
    call(
        &node,
        "PUT",
        "/nested",
        &json!({"settings": {"index.knn": true},
        "mappings": {"properties": {"children": {"type": "nested", "properties": {"v": field}}}}}),
    );
    for (index, nested) in [("filtered", false), ("nested", true)] {
        let docs: Vec<_> = if nested {
            vectors.chunks(16).map(|children| json!({"children": children.iter().map(|v| json!({"v": v})).collect::<Vec<_>>()})).collect()
        } else {
            vectors
                .iter()
                .enumerate()
                .map(|(id, v)| json!({"v": v, "bucket": if id % 2 == 0 {"even"} else {"odd"}}))
                .collect()
        };
        let mut bulk = String::new();
        for (id, doc) in docs.iter().enumerate() {
            bulk.push_str(&json!({"index": {"_id": id.to_string()}}).to_string());
            bulk.push('\n');
            bulk.push_str(&doc.to_string());
            bulk.push('\n');
        }
        let reply = support::request(
            node.addr(),
            "POST",
            &format!("/{index}/_bulk?refresh=true"),
            Some(bulk.as_bytes()),
        );
        assert_eq!(reply.status, 200, "{}", reply.text());
        assert_eq!(
            serde_json::from_str::<Value>(&reply.text()).expect("json")["errors"],
            false
        );
    }
    let mut improved = false;
    for target in vectors.iter().step_by(191).take(8) {
        let mut truth: Vec<_> = vectors
            .iter()
            .enumerate()
            .map(|(id, v)| {
                let d: f32 = target.iter().zip(v).map(|(a, b)| (a - b).powi(2)).sum();
                (id, d)
            })
            .collect();
        truth.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
        let even: Vec<_> = truth
            .iter()
            .filter(|(id, _)| id % 2 == 0)
            .take(10)
            .map(|(id, _)| *id)
            .collect();
        let filtered = scored_search(
            &node,
            target,
            "filtered",
            10,
            json!({"method_parameters": {"ef_search": 2048}, "filter": {"term": {"bucket": "even"}}}),
        );
        assert_eq!(
            filtered, even,
            "the filter limits the candidate set before final k"
        );
        let mut seen = [false; 96];
        let exact: Vec<_> = truth
            .iter()
            .filter_map(|(id, _)| {
                let parent = id / 16;
                (!std::mem::replace(&mut seen[parent], true)).then_some(parent)
            })
            .take(10)
            .collect();
        let shallow = search_field(
            &node,
            target,
            "nested",
            10,
            json!({"method_parameters": {"ef_search": 10}}),
            ("children.v", Some("children"), Some(false)),
        );
        let deep = search_field(
            &node,
            target,
            "nested",
            10,
            json!({"method_parameters": {"ef_search": 2048}}),
            ("children.v", Some("children"), Some(true)),
        );
        assert_eq!(
            deep, exact,
            "deep nested search ranks each parent's best child"
        );
        improved |= shallow != exact;
    }
    assert!(
        improved,
        "the corpus must distinguish nested candidate depths"
    );
}

#[test]
#[ignore = "slow"]
fn candidate_limits_and_rescore_values_are_checked_through_rest() {
    let dir = TempDir::new("knn-controls-boundary");
    let node = boot(dir.path());
    call(
        &node,
        "PUT",
        "/boundary",
        &json!({"settings": {"index.knn": true},
        "mappings": {"properties": {"v": {"type": "knn_vector", "dimension": 8,
            "method": {"engine": "lucene", "name": "hnsw"}}}}}),
    );
    let bulk: String = vectors(32)
        .iter()
        .enumerate()
        .map(|(id, vector)| {
            format!(
                "{}\n{}\n",
                json!({"index": {"_id": id.to_string()}}),
                json!({"v": vector})
            )
        })
        .collect();
    let wrote = support::request(
        node.addr(),
        "POST",
        "/boundary/_bulk?refresh=true",
        Some(bulk.as_bytes()),
    );
    assert_eq!(wrote.status, 200, "{}", wrote.text());
    assert_eq!(
        serde_json::from_str::<Value>(&wrote.text()).expect("json")["errors"],
        false
    );
    let target = [0.5; 8];
    scored_search(
        &node,
        &target,
        "boundary",
        10,
        json!({"method_parameters": {"ef_search": 10000}}),
    );
    for depth in [10001, i32::MAX] {
        let query = json!({"query": {"knn": {"v": {"vector": target, "k": 10, "method_parameters": {"ef_search": depth}}}}});
        let refused = support::request(
            node.addr(),
            "POST",
            "/boundary/_search",
            Some(query.to_string().as_bytes()),
        );
        assert_eq!(refused.status, 400, "{}", refused.text());
        assert!(
            refused.text().contains("ef_search above [10000]"),
            "{}",
            refused.text()
        );
    }
    for rescore in [
        json!(false),
        json!(true),
        json!({}),
        json!({"oversample_factor": 1}),
        json!({"oversample_factor": 100}),
    ] {
        scored_search(&node, &target, "boundary", 10, json!({"rescore": rescore}));
    }
    for factor in [0.5, 101.0] {
        let query = json!({"query": {"knn": {"v": {"vector": target, "k": 10, "rescore": {"oversample_factor": factor}}}}});
        let refused = support::request(
            node.addr(),
            "POST",
            "/boundary/_search",
            Some(query.to_string().as_bytes()),
        );
        assert_eq!(refused.status, 400, "{}", refused.text());
        assert!(
            refused.text().contains("Oversample factor"),
            "{}",
            refused.text()
        );
    }
    for (index, field) in [
        (
            "radial-faiss",
            json!({"type":"knn_vector","dimension":8,"method":{"engine":"faiss","name":"hnsw"}}),
        ),
        ("radial-default", json!({"type":"knn_vector","dimension":8})),
    ] {
        call(
            &node,
            "PUT",
            &format!("/{index}"),
            &json!({"settings":{"index.knn":true},"mappings":{"properties":{"v":field}}}),
        );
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
