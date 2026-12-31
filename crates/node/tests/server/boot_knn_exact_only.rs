//! Stock exact-only vector requests through the HTTP node and S3 emulator.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use std::sync::Arc;

use oss_blob::emulator::http::S3Server;
use oss_blob::s3::sigv4::Credentials;
use oss_blob::{BlobStore, Emulator, S3Op};
use oss_node::boot::{Node, NodeConfig, start};
use serde_json::Value;

use crate::support;

const BUCKET: &str = "exact-knn";
const REGION: &str = "us-east-1";

fn boot(endpoint: &str) -> Node {
    boot_with_overlay(endpoint, "false")
}

fn boot_with_overlay(endpoint: &str, overlay: &str) -> Node {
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
                "OSS_TAIL_OVERLAY" => overlay,
                "OSS_REFRESH_VISIBILITY" if overlay == "true" => "owner",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid config");
    start(&config).expect("node")
}

fn compare_hits(reply: &Value, expected: &Value) {
    let actual = reply["hits"]["hits"].as_array().unwrap();
    let expected = expected["hits"].as_array().unwrap();
    assert_eq!(actual.len(), expected.len(), "{reply}");
    for (actual, expected) in actual.iter().zip(expected) {
        assert_eq!(actual["_id"], expected["_id"]);
        assert_eq!(actual["_score"].as_f64(), expected["_score"].as_f64());
    }
}

fn replay(node: &Node, recording: &Value, include: impl Fn(&str) -> bool) {
    assert_eq!(recording["opensearch"], "3.10.0");
    assert_eq!(recording["knn"], "3.10.0.0");
    for case in recording["cases"].as_array().unwrap() {
        let path = case["path"].as_str().unwrap();
        if !include(path) {
            continue;
        }
        let method = case["method"].as_str().unwrap();
        let request = (!case["request"].is_null()).then(|| case["request"].to_string());
        let reply = support::request(
            node.addr(),
            method,
            path,
            request.as_deref().map(str::as_bytes),
        );
        let status = case["status"].as_u64().unwrap();
        assert_eq!(
            u64::from(reply.status),
            status,
            "{method} {path}: {}",
            reply.text()
        );
        let actual: Value = serde_json::from_str(&reply.text()).unwrap();
        let expected = &case["response"];
        match reply.status {
            200 if path.ends_with("/_search") => compare_hits(&actual, expected),
            400 if path.ends_with("/_search") => {
                assert_eq!(actual["error"]["type"], expected["type"]);
                let cause = expected["cause"].as_str().unwrap();
                assert!(actual.to_string().contains(cause), "{actual}");
            }
            400 => {
                assert_eq!(actual["error"]["type"], expected["type"]);
                assert!(
                    actual
                        .to_string()
                        .contains(expected["reason"].as_str().unwrap()),
                    "{actual}"
                );
            }
            201 => {
                assert_eq!(actual["_id"], expected["_id"]);
                assert_eq!(actual["result"], expected["result"]);
            }
            _ => assert_eq!(&actual, expected, "{method} {path}"),
        }
    }
}

#[test]
fn exact_only_vectors_replay_stock_float_scores_and_ann_refusal() {
    let server = S3Server::start(
        Arc::new(Emulator::new(1 << 28, 9)),
        BUCKET,
        REGION,
        Credentials::new("a", "s"),
    )
    .expect("S3 front end");
    let node = boot(&server.endpoint());
    let create = serde_json::from_str(include_str!(
        "../../../../fixtures/stock-plugins/exact-only-recording.json"
    ))
    .expect("stock create recording");
    replay(&node, &create, |_| true);

    let missing = support::request(
        node.addr(),
        "PUT",
        "/flat/_doc/missing?refresh=true",
        Some(b"{}"),
    );
    assert_eq!(missing.status, 201, "{}", missing.text());
    let filtered = ok(
        &node,
        "POST",
        "/flat/_search",
        Some(
            r#"{"size":2,"query":{"script_score":{
            "query":{"bool":{"must_not":[{"ids":{"values":["a"]}}]}},
            "script":{"lang":"knn","source":"knn_score","params":{
                "field":"v","query_value":[1,0],"space_type":"l2"
            }}
        }}}"#,
        ),
    );
    compare_hits(
        &filtered,
        &serde_json::json!({"hits":[{"_id":"b","_score":0.5},{"_id":"missing","_score":0.0}]}),
    );

    // `min_score` keeps what scores at least it once boosted, as
    // `ScriptScoreQuery`'s `MinScoreScorer` over `score * boost` does: a
    // floor above 1 too.
    let floored = ok(
        &node,
        "POST",
        "/flat/_search",
        Some(
            r#"{"size":3,"query":{"script_score":{
            "query":{"bool":{"must_not":[{"ids":{"values":["a"]}}]}},
            "boost":4,"min_score":1.2,
            "script":{"lang":"knn","source":"knn_score","params":{
                "field":"v","query_value":[1,0],"space_type":"l2"
            }}
        }}}"#,
        ),
    );
    compare_hits(
        &floored,
        &serde_json::json!({"hits":[{"_id":"b","_score":2.0}]}),
    );
    assert_eq!(floored["hits"]["total"]["value"], 1, "{floored}");

    let other_spaces = serde_json::from_str(include_str!(
        "../../../../fixtures/stock-plugins/exact-only-update-recording.json"
    ))
    .expect("stock mapping update recording");
    replay(&node, &other_spaces, |path| {
        path.starts_with("/flat-dv-false")
    });
}

#[test]
fn exact_score_sees_unpublished_vectors_and_masks_committed_hits() {
    let emulator = Arc::new(Emulator::new(1 << 28, 9));
    let server = S3Server::start(
        Arc::clone(&emulator),
        BUCKET,
        REGION,
        Credentials::new("a", "s"),
    )
    .unwrap();
    let node = boot_with_overlay(&server.endpoint(), "true");
    assert!(node.tail_on());
    ok(
        &node,
        "PUT",
        "/exact-overlay",
        Some(
            r#"{"settings":{"index.knn":false,"number_of_replicas":0,"refresh_interval":"-1"},"mappings":{"properties":{"v":{"type":"knn_vector","dimension":2}}}}"#,
        ),
    );
    let committed = concat!(
        r#"{"index":{"_id":"replace"}}"#,
        "\n",
        r#"{"v":[1,0]}"#,
        "\n",
        r#"{"index":{"_id":"remove"}}"#,
        "\n",
        r#"{"v":[0,0]}"#,
        "\n",
    );
    let result = ok(
        &node,
        "POST",
        "/exact-overlay/_bulk?refresh=true",
        Some(committed),
    );
    assert_eq!(result["errors"], false);
    let pool = oss_mem::Pool::Transport;
    let budget = oss_mem::MemoryBudget::new(
        &oss_mem::BudgetConfig::new(1 << 20)
            .with_pool(pool, 1 << 20)
            .unwrap(),
    );
    let buffers = oss_mem::BufferPool::new(&budget, pool, oss_mem::SMALL_BUFFER, 8).unwrap();
    let store = oss_blob::PooledStore::new(oss_blob::Shared::new(emulator), buffers);
    let published = || oss_reader::ShardFiles::open(&store, "", "exact-overlay", 0).unwrap();
    let initial = published();
    let query = r#"{"size":3,"query":{"script_score":{"query":{"match_all":{}},"script":{"lang":"knn","source":"knn_score","params":{"field":"v","query_value":[1,0],"space_type":"l2"}}}}}"#;
    let search = || ok(&node, "POST", "/exact-overlay/_search", Some(query));
    compare_hits(
        &search(),
        &serde_json::json!({"hits":[{"_id":"replace","_score":1.0},{"_id":"remove","_score":0.5}]}),
    );

    ok(
        &node,
        "PUT",
        "/_cluster/settings",
        Some(r#"{"persistent":{"serverless.search.refresh_visibility":"serving"}}"#),
    );
    let started = std::time::Instant::now();
    while node.refresh_visibility() != Some(oss_node::writer::RefreshVisibility::Serving) {
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    let pending = concat!(
        r#"{"index":{"_id":"replace"}}"#,
        "\n",
        r#"{"v":[1,1]}"#,
        "\n",
        r#"{"index":{"_id":"new"}}"#,
        "\n",
        r#"{"v":[1,0]}"#,
        "\n",
        r#"{"delete":{"_id":"remove"}}"#,
        "\n",
    );
    let result = ok(
        &node,
        "POST",
        "/exact-overlay/_bulk?refresh=true",
        Some(pending),
    );
    assert_eq!(result["errors"], false);
    compare_hits(
        &search(),
        &serde_json::json!({"hits":[{"_id":"new","_score":1.0},{"_id":"replace","_score":0.5}]}),
    );
    assert_eq!(published(), initial);
}

fn ok(node: &Node, method: &str, path: &str, body: Option<&str>) -> Value {
    let reply = support::request(node.addr(), method, path, body.map(str::as_bytes));
    assert_eq!(reply.status, 200, "{method} {path}: {}", reply.text());
    serde_json::from_str(&reply.text()).unwrap()
}

#[derive(Debug)]
struct Io {
    requests: [u64; S3Op::ALL.len()],
    bytes_read: u64,
    bytes_written: u64,
}

impl Io {
    fn sample(server: &S3Server) -> Self {
        let meter = server.store().meter();
        Io {
            requests: S3Op::ALL.map(|op| meter.count(op)),
            bytes_read: meter.bytes_read(),
            bytes_written: meter.bytes_written(),
        }
    }

    fn since(&self, server: &S3Server) -> Self {
        let after = Self::sample(server);
        Io {
            requests: std::array::from_fn(|i| after.requests[i].saturating_sub(self.requests[i])),
            bytes_read: after.bytes_read.saturating_sub(self.bytes_read),
            bytes_written: after.bytes_written.saturating_sub(self.bytes_written),
        }
    }
}

#[test]
#[ignore = "prints S3 emulator measurements for exact-only vectors"]
fn exact_only_s3_requests_and_bytes() {
    use std::fmt::Write;
    const DOCS: u16 = 1536;
    const DIM: u16 = 32;
    let server = S3Server::start(
        Arc::new(Emulator::new(1 << 28, 19)),
        BUCKET,
        REGION,
        Credentials::new("a", "s"),
    )
    .unwrap();
    let node = boot(&server.endpoint());
    ok(
        &node,
        "PUT",
        "/_cluster/settings",
        Some(concat!(
            r#"{"persistent":{"serverless.wal.node_log.commits.staging":false,"#,
            r#""serverless.wal.node_log.commits.logged":false,"#,
            r#""serverless.wal.node_log.commits.open_from_logged":false}}"#,
        )),
    );
    drop(node);
    let node = boot(&server.endpoint());
    let mapping = serde_json::json!({
        "settings":{"index.knn":false,"number_of_replicas":0,"refresh_interval":"-1"},
        "mappings":{"properties":{"v":{"type":"knn_vector","dimension":DIM}}}
    })
    .to_string();
    for path in ["/flat-source", "/flat-target"] {
        ok(&node, "PUT", path, Some(&mapping));
    }
    // ARITH: fixture divisors are positive constants and the coordinate is finite.
    #[allow(clippy::arithmetic_side_effects)]
    fn vector(id: u16) -> Vec<f32> {
        std::iter::once(f32::from(id) / f32::from(DOCS))
            .chain((1..DIM).map(|d| {
                f32::from(id.wrapping_mul(17).wrapping_add(d.wrapping_mul(31)) % 251) / 251.0
            }))
            .collect()
    }
    for batch in (0..DOCS).step_by(256) {
        let mut bulk = String::new();
        for id in batch..batch.saturating_add(256).min(DOCS) {
            writeln!(
                bulk,
                "{}",
                serde_json::json!({"index":{"_id":id.to_string()}})
            )
            .unwrap();
            writeln!(bulk, "{}", serde_json::json!({"v":vector(id)})).unwrap();
        }
        let wrote = ok(&node, "POST", "/flat-source/_bulk", Some(&bulk));
        assert_eq!(wrote["errors"], false, "{wrote}");
    }
    ok(&node, "POST", "/flat-source/_refresh", None);

    let client: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(180)))
        .build()
        .into();
    let before = Io::sample(&server);
    let mut copied = client
        .post(format!("http://{}/_reindex", node.addr()))
        .header("content-type", "application/json")
        .send(r#"{"source":{"index":"flat-source"},"dest":{"index":"flat-target"}}"#)
        .unwrap();
    let copied: Value = serde_json::from_str(&copied.body_mut().read_to_string().unwrap()).unwrap();
    assert_eq!(copied["created"], DOCS);
    println!(
        "reindex {:?} (request order {:?})",
        before.since(&server),
        S3Op::ALL
    );
    let before = Io::sample(&server);
    ok(&node, "POST", "/flat-target/_refresh", None);
    println!("refresh {:?}", before.since(&server));
    drop(node);

    let node = boot(&server.endpoint());
    let before = Io::sample(&server);
    ok(
        &node,
        "POST",
        "/flat-target/_search",
        Some(r#"{"size":1,"_source":false}"#),
    );
    println!("cold lexical {:?}", before.since(&server));
    drop(node);

    let node = boot(&server.endpoint());
    let q = serde_json::json!({
        "size":1,"_source":false,
        "query":{"script_score":{"query":{"match_all":{}},"script":{
            "lang":"knn","source":"knn_score",
            "params":{"field":"v","space_type":"l2","query_value":vector(19)}
        }}}
    })
    .to_string();
    for label in ["cold exact", "warm exact"] {
        let before = Io::sample(&server);
        let answer = ok(&node, "POST", "/flat-target/_search", Some(&q));
        assert_eq!(answer["hits"]["hits"][0]["_id"], "19");
        let cost = before.since(&server);
        println!("{label} {cost:?}");
        assert_eq!(cost.bytes_written, 0);
        if label == "warm exact" {
            assert_eq!(cost.requests, [0; S3Op::ALL.len()]);
            assert_eq!(cost.bytes_read, 0);
        }
    }
}
