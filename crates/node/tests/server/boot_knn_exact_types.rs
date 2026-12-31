//! Exact-only byte, half-float and binary vectors through the HTTP node:
//! written as the k-NN plugin writes them and scored by its `knn_score`
//! formulas (docs/specs/stock-index-schema AC-8).

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use std::sync::Arc;

use oss_blob::Emulator;
use oss_blob::emulator::http::S3Server;
use oss_blob::s3::sigv4::Credentials;
use oss_node::boot::{Node, NodeConfig, start};
use serde_json::Value;

use crate::support;

const BUCKET: &str = "exact-types";
const REGION: &str = "us-east-1";

fn boot(endpoint: &str) -> Node {
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "s3",
                "OSS_S3_ENDPOINT" => endpoint,
                "OSS_S3_BUCKET" => BUCKET,
                "OSS_S3_REGION" => REGION,
                "OSS_S3_ACCESS_KEY" => "a",
                "OSS_S3_SECRET_KEY" => "s",
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                "OSS_KNN" => "true",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid config");
    start(&config).expect("node")
}

fn script(field: &str, vector: &str, space: &str, query: &str) -> String {
    format!(
        r#"{{"size":5,"query":{{"script_score":{{"query":{query},"script":{{"lang":"knn","source":"knn_score","params":{{"field":"{field}","query_value":{vector},"space_type":"{space}"}}}}}}}}}}"#
    )
}

#[test]
fn byte_and_half_float_vectors_score_as_the_plugin_scores_them() {
    let server = S3Server::start(
        Arc::new(Emulator::new(1 << 28, 9)),
        BUCKET,
        REGION,
        Credentials::new("a", "s"),
    )
    .expect("S3 front end");
    let node = boot(&server.endpoint());
    let call = |method: &str, path: &str, body: &str| {
        support::request(node.addr(), method, path, Some(body.as_bytes()))
    };
    let created = call(
        "PUT",
        "/typed",
        r#"{"settings":{"index.knn":false,"number_of_replicas":0},"mappings":{"properties":{
            "b":{"type":"knn_vector","dimension":4,"data_type":"byte"},
            "h":{"type":"knn_vector","dimension":2,"data_type":"half_float"},
            "bits":{"type":"knn_vector","dimension":16,"data_type":"binary"}}}}"#,
    );
    assert_eq!(created.status, 200, "{}", created.text());
    let bulk = concat!(
        r#"{"index":{"_id":"a"}}"#,
        "\n",
        r#"{"b":[1,2,-128,5],"h":[1,-2.5],"bits":[5,-1]}"#,
        "\n",
        r#"{"index":{"_id":"zero"}}"#,
        "\n",
        r#"{"b":[0,0,0,0],"h":[0.1,0],"bits":[0,0]}"#,
        "\n",
    );
    let written = call("POST", "/typed/_bulk?refresh=true", bulk);
    assert_eq!(written.status, 200, "{}", written.text());
    assert!(
        written.text().contains(r#""errors":false"#),
        "{}",
        written.text()
    );

    let only_a = r#"{"ids":{"values":["a"]}}"#;
    let score = |body: String| {
        let reply = call("POST", "/typed/_search", &body);
        assert_eq!(reply.status, 200, "{}", reply.text());
        let reply: Value = serde_json::from_str(&reply.text()).unwrap();
        reply["hits"]["hits"][0]["_score"].as_f64().unwrap() as f32
    };
    // The plugin's byte formulas: integer distances, `1 + cos` for cosine.
    for (space, expected) in [
        ("l2", 1.325_223e-5f32),
        ("l1", 0.002_739_726),
        ("linf", 0.003_906_25),
        ("innerproduct", 6.077_549_6e-5),
        ("cosinesimil", 0.205_668_63),
    ] {
        let got = score(script("b", "[3,-100,127,0]", space, only_a));
        assert_eq!(got.to_bits(), expected.to_bits(), "{space}: {got}");
    }
    // Half floats read back as the floats they were.
    assert_eq!(score(script("h", "[1,-2.5]", "l2", only_a)), 1.0);
    // A zero byte vector's cosine is NaN, which `ScriptScoreQuery` refuses.
    let all = r#"{"match_all":{}}"#;
    let nan = call(
        "POST",
        "/typed/_search",
        &script("b", "[1,1,1,1]", "cosinesimil", all),
    );
    assert_eq!(nan.status, 400, "{}", nan.text());
    assert!(
        nan.text().contains("Must be a non-negative score"),
        "{}",
        nan.text()
    );
    // A binary field takes only hamming, which this node does not serve.
    let binary = call(
        "POST",
        "/typed/_search",
        &script("bits", "[5,-1]", "l2", all),
    );
    assert_eq!(binary.status, 400, "{}", binary.text());
    assert!(
        binary.text().contains("but got BINARY"),
        "{}",
        binary.text()
    );
}
