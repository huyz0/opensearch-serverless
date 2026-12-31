//! Unary k-NN protobuf calls against stock recordings and the secured REST entry point.
#![cfg(all(
    feature = "edge",
    feature = "reader",
    feature = "writer",
    feature = "coordinator"
))]

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;
use serde_json::{Value, json};

use super::boot_grpc::{SEARCH, base64_free, grpc, grpc_as, rest};
use crate::support;

const ADMIN: &str = "admin:Adm1n!Password";
const USER: &str = "u:Zz9!longEnough";

fn boot(dir: &TempDir, secured: bool) -> Node {
    let hash = bcrypt::hash("Adm1n!Password", 4).expect("hash");
    let config = NodeConfig::from_lookup(|key| match key {
        "OSS_NODE_ID" => Some("grpc-knn".into()),
        "OSS_STORE" => Some("fs".into()),
        "OSS_FS_ROOT" => Some(dir.path().display().to_string()),
        "OSS_MEMORY_BYTES" => Some("8589934592".into()),
        "OSS_SECURITY_ADMIN_USER" if secured => Some("admin".into()),
        "OSS_SECURITY_ADMIN_HASH" if secured => Some(hash.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" | "OSS_EDGE_GRPC_ADDR" => {
            Some(crate::spare_addr().into())
        }
        _ => None,
    })
    .expect("config");
    start(&config).expect("starts")
}

const MAPPING: &str = r#"{"settings":{"index.knn":true},"mappings":{"properties":{"v":{"type":"knn_vector","dimension":2,"method":{"name":"hnsw","engine":"lucene"}}}}}"#;

fn secured_rest(node: &Node, path: &str, body: &Value) {
    let reply = support::request_as(
        node.addr(),
        "PUT",
        path,
        Some(body.to_string().as_bytes()),
        Some(ADMIN),
    );
    assert!(matches!(reply.status, 200 | 201), "{}", reply.text());
}

#[test]
#[ignore = "slow"]
fn knn_grpc_preserves_authentication_and_index_authorization() {
    let dir = TempDir::new("grpc-knn-security");
    let node = boot(&dir, true);
    for (path, body) in [
        (
            "/_plugins/_security/api/internalusers/u",
            json!({"password":"Zz9!longEnough"}),
        ),
        (
            "/_plugins/_security/api/roles/r",
            json!({"index_permissions":[{"index_patterns":["docs"],"allowed_actions":["indices:data/read/search"]}]}),
        ),
        (
            "/_plugins/_security/api/rolesmapping/r",
            json!({"users":["u"]}),
        ),
        ("/docs", serde_json::from_str(MAPPING).expect("mapping")),
        ("/secret", serde_json::from_str(MAPPING).expect("mapping")),
        ("/docs/_doc/1?refresh=true", json!({"v":[1,0]})),
        ("/secret/_doc/1?refresh=true", json!({"v":[1,0]})),
    ] {
        secured_rest(&node, path, &body);
    }
    let request = |index| json!({"index":[index],"searchRequestBody":{"query":{"knn":{"field":"v","vector":[1,0],"k":1}}}});
    let missing = grpc(
        &node,
        SEARCH,
        "SearchRequest",
        "SearchResponse",
        &request("docs"),
    )
    .expect_err("unauthenticated");
    assert_eq!(missing.0, 16, "{missing:?}");
    let allowed = grpc_as(
        &node,
        SEARCH,
        "SearchRequest",
        "SearchResponse",
        &request("docs"),
        Some(USER),
    )
    .expect("authorized search");
    assert_eq!(allowed["hits"]["hits"][0]["xId"], "1");
    let denied = grpc_as(
        &node,
        SEARCH,
        "SearchRequest",
        "SearchResponse",
        &request("secret"),
        Some(USER),
    )
    .expect_err("index denied");
    assert_eq!(denied.0, 7, "{denied:?}");
    assert!(denied.1.contains("indices:data/read/search"), "{denied:?}");
}

/// A stock REST query expressible in the supported protobuf subset.
fn proto_query(q: &Value) -> Option<Value> {
    let (name, body) = q.as_object()?.iter().next()?;
    match name.as_str() {
        "knn" => {
            let (field, params) = body.as_object()?.iter().next()?;
            if !params.get("vector").is_some_and(Value::is_array) {
                return None;
            }
            let mut out = json!({"field":field});
            for (name, value) in params.as_object()? {
                let mapped = match name.as_str() {
                    "vector" => {
                        if !value.as_array()?.iter().all(Value::is_number) {
                            return None;
                        }
                        "vector"
                    }
                    "k" | "boost" => name,
                    "min_score" => "minScore",
                    "max_distance" => "maxDistance",
                    "expand_nested_docs" if value.is_boolean() => "expandNestedDocs",
                    "filter" => {
                        out["filter"] = proto_query(value)?;
                        continue;
                    }
                    "rescore" => {
                        out["rescore"] = if value.is_boolean() {
                            json!({"enable":value})
                        } else {
                            let object = value.as_object()?;
                            if object.keys().any(|k| k != "oversample_factor") {
                                return None;
                            }
                            match object.get("oversample_factor") {
                                Some(n) => json!({"context":{"oversampleFactor":n}}),
                                None => json!({"context":{}}),
                            }
                        };
                        continue;
                    }
                    _ => return None,
                };
                out[mapped] = value.clone();
            }
            Some(json!({"knn":out}))
        }
        "term" => {
            let (field, value) = body.as_object()?.iter().next()?;
            Some(json!({"term":{"field":field,"value":{"string":value.as_str()?}}}))
        }
        "bool" => {
            let mut out = json!({});
            for (clause, queries) in body.as_object()? {
                let mapped = match clause.as_str() {
                    "must_not" => "mustNot",
                    "must" | "filter" | "should" => clause,
                    _ => return None,
                };
                let queries: Option<Vec<_>> = queries.as_array()?.iter().map(proto_query).collect();
                out[mapped] = json!(queries?);
            }
            Some(json!({"bool":out}))
        }
        _ => None,
    }
}

fn request(index: &str, body: &Value) -> Option<Value> {
    let mut out =
        json!({"index":[index],"searchRequestBody":{"query":proto_query(&body["query"])?}});
    for (key, value) in body.as_object()? {
        match key.as_str() {
            "query" => {}
            "size" | "from" => out["searchRequestBody"][key] = value.clone(),
            "track_total_hits" if value.is_boolean() => {
                out["searchRequestBody"]["trackTotalHits"] = json!({"enabled":value})
            }
            "_source" if value.is_boolean() => out["xSource"] = json!({"fetch":value}),
            _ => return None,
        }
    }
    Some(out)
}

fn close(got: f64, expected: f64) {
    assert!((got - expected).abs() < 0.000_001, "{got} vs {expected}");
}

fn assert_hits(grpc: &Value, rest: &Value) {
    let hits = grpc["hits"]["hits"].as_array().cloned().unwrap_or_default();
    let expected = rest["hits"]["hits"].as_array().expect("rest hits");
    assert_eq!(hits.len(), expected.len(), "{grpc}");
    for (got, expected) in hits.iter().zip(expected) {
        assert_eq!(got["xId"], expected["_id"]);
        assert_eq!(got["xIndex"], expected["_index"]);
        assert_eq!(
            got["xScore"]["double"].as_f64().expect("score"),
            f64::from(expected["_score"].as_f64().expect("score") as f32),
            "stock protobuf scores widen the hit's float value"
        );
        if let Some(source) = expected.get("_source") {
            assert_eq!(
                got["xSource"],
                base64_free::encode(source.to_string().as_bytes())
            );
        } else {
            assert!(got["xSource"].is_null());
        }
    }
    for key in ["total", "successful", "failed", "skipped"] {
        assert_eq!(
            grpc["xShards"][key].as_u64().unwrap_or(0),
            rest["_shards"][key].as_u64().unwrap_or(0)
        );
    }
    if let Some(total) = rest["hits"].get("total") {
        let got = &grpc["hits"]["total"]["totalHits"];
        assert_eq!(
            got["value"]
                .as_str()
                .unwrap_or("0")
                .parse::<u64>()
                .expect("total"),
            total["value"].as_u64().expect("total")
        );
        assert_eq!(
            got["relation"].as_str().unwrap_or("TOTAL_HITS_RELATION_EQ"),
            format!(
                "TOTAL_HITS_RELATION_{}",
                total["relation"].as_str().expect("relation").to_uppercase()
            )
        );
    } else {
        assert!(grpc["hits"]["total"].is_null());
    }
}

#[test]
#[ignore = "slow"]
fn knn_grpc_matches_pinned_stock_fixtures_and_rest() {
    let dir = TempDir::new("grpc-knn-stock");
    let node = boot(&dir, false);
    let mut compared = 0usize;
    for (fixture, expected_count) in [
        (
            include_str!("../../../../fixtures/compat/knn-search/knn-search-l2.json"),
            22,
        ),
        (
            include_str!("../../../../fixtures/compat/knn-search/knn-search-cosine.json"),
            22,
        ),
        (
            include_str!("../../../../fixtures/compat/knn-search/knn-search-innerproduct.json"),
            22,
        ),
        (
            include_str!("../../../../fixtures/compat/knn-search/knn-radial-l2.json"),
            3,
        ),
        (
            include_str!("../../../../fixtures/compat/knn-search/knn-radial-cosine.json"),
            3,
        ),
        (
            include_str!("../../../../fixtures/compat/knn-search/knn-radial-innerproduct.json"),
            3,
        ),
        (
            include_str!("../../../../fixtures/compat/knn-options/knn-lucene-query-options.json"),
            11,
        ),
    ] {
        let fixture: Value = serde_json::from_str(fixture).expect("fixture");
        assert_eq!(fixture["recorded_from"]["version"], "3.10.0");
        let before = compared;
        for step in fixture["steps"].as_array().expect("steps") {
            let r = &step["request"];
            let path = r["path"].as_str().expect("path");
            let method = r["method"].as_str().expect("method");
            let body = r.get("body").map(Value::to_string).or_else(|| {
                r["ndjson"]
                    .as_array()
                    .map(|rows| rows.iter().map(|v| format!("{v}\n")).collect::<String>())
            });
            if !path.ends_with("/_search") {
                let target = if r["query"]["refresh"] == "true" {
                    format!("{path}?refresh=true")
                } else {
                    path.into()
                };
                let (status, body) = rest(&node, method, &target, body.as_deref());
                assert_eq!(
                    u64::from(status),
                    step["response"]["status"].as_u64().expect("status"),
                    "{body}"
                );
                continue;
            }
            let index = path.trim_start_matches('/').trim_end_matches("/_search");
            let Some(request) = request(index, &r["body"]) else {
                let name = step["name"].as_str().expect("case name");
                assert!(
                    matches!(
                        name,
                        "no vector"
                            | "unknown parameter"
                            | "non-numeric component"
                            | "flat form"
                            | "empty knn"
                            | "ef_search"
                            | "ef_search below k"
                            | "ef_search zero"
                            | "ef_search negative"
                            | "ef_search string"
                            | "ef_search float"
                            | "method_parameters empty"
                            | "method_parameters unknown key"
                            | "method_parameters with nprobes and ef_search"
                            | "method_parameters not an object"
                            | "rescore unknown key"
                            | "rescore string"
                            | "expand_nested_docs string"
                            | "ignore_unmapped true"
                            | "unmapped field ignore_unmapped"
                            | "_name"
                            | "_name with include_named_queries_score"
                            | "k and method_parameters with filter"
                            | "min_score with ef_search"
                    ),
                    "unreviewed fixture exclusion: {name}"
                );
                continue;
            };
            let (status, answer) = rest(&node, method, path, body.as_deref());
            let stock = &step["response"]["body"];
            assert_eq!(
                u64::from(status),
                step["response"]["status"].as_u64().expect("stock status"),
                "{}: {answer}",
                step["name"]
            );
            let got = grpc(&node, SEARCH, "SearchRequest", "SearchResponse", &request);
            if status == 200 {
                let got = got.unwrap_or_else(|e| panic!("{}: {e:?}", step["name"]));
                assert_hits(&got, &answer);
                assert_eq!(answer["hits"]["total"], stock["hits"]["total"]);
                assert_eq!(
                    got["timedOut"].as_bool().unwrap_or(false),
                    answer["timed_out"].as_bool().expect("timeout")
                );
                if let Some(max) = answer["hits"]["max_score"].as_f64() {
                    close(
                        got["hits"]["maxScore"]["float"]
                            .as_f64()
                            .expect("max score"),
                        max,
                    );
                }
                // Stock and node sources may use different numeric spellings; compare ids and scores directly.
                let expected = stock["hits"]["hits"].as_array().expect("stock hits");
                let actual = answer["hits"]["hits"].as_array().expect("rest hits");
                assert_eq!(actual.len(), expected.len(), "{}", step["name"]);
                for (a, e) in actual.iter().zip(expected) {
                    assert_eq!(a["_id"], e["_id"], "{}", step["name"]);
                    close(
                        a["_score"].as_f64().expect("score"),
                        e["_score"].as_f64().expect("stock score"),
                    );
                }
            } else {
                let (code, text) = got.expect_err("validation error");
                assert_eq!(code, 3, "{text}");
                let error: Value = serde_json::from_str(&text).expect("REST error body");
                assert_eq!(error, answer);
                assert_eq!(
                    error["error"]["type"], stock["error"]["type"],
                    "{}",
                    step["name"]
                );
                assert_eq!(
                    error["error"]["reason"], stock["error"]["reason"],
                    "{}",
                    step["name"]
                );
            }
            compared += 1;
        }
        assert_eq!(
            compared.saturating_sub(before),
            expected_count,
            "{}",
            fixture["name"]
        );
    }
    assert_eq!(compared, 86, "supported fixture cases");
}
