//! docs/specs/native-ann AC-12: every `disk_hnsw` quantizer indexes, reopens
//! on a cold node and searches, at the same object-store requests.

use std::sync::Arc;

use oss_blob::emulator::http::S3Server;
use oss_blob::s3::sigv4::Credentials;
use oss_blob::{Emulator, S3Op};
use oss_node::boot::Node;
use serde_json::json;

use super::{DIM, DOCS, Traffic, boot_with_staging, call, publish_directly, vector};
use crate::support;

fn create(node: &Node, name: &str, quantizer: Option<&str>) {
    let mut method = json!({"engine": "extended", "name": "disk_hnsw", "space_type": "l2"});
    if let Some(quantizer) = quantizer {
        method["parameters"] = json!({"quantizer": quantizer});
    }
    let mapping = json!({
        "settings": {"index.knn": true, "number_of_replicas": 0, "refresh_interval": "-1"},
        "mappings": {"properties": {"v": {
            "type": "knn_vector", "dimension": DIM, "method": method
        }}}
    });
    call(node, "PUT", &format!("/{name}"), Some(&mapping.to_string()));
    for batch in (0..DOCS).step_by(512) {
        let mut body = String::new();
        for id in batch..batch + 512 {
            body.push_str(&json!({"index": {"_index": name, "_id": id.to_string()}}).to_string());
            body.push('\n');
            body.push_str(&json!({"v": vector(id)}).to_string());
            body.push('\n');
        }
        let reply = support::request(node.addr(), "POST", "/_bulk", Some(body.as_bytes()));
        assert_eq!(reply.status, 200, "{}", reply.text());
        assert!(
            reply.text().contains("\"errors\":false"),
            "{}",
            reply.text()
        );
    }
    call(node, "POST", &format!("/{name}/_refresh"), None);
}

#[test]
#[allow(clippy::print_stdout)]
fn every_disk_hnsw_quantizer_reopens_cold_and_searches_at_the_same_requests() {
    let server = S3Server::start(
        Arc::new(Emulator::new(1 << 28, 19)),
        "ann",
        "us-east-1",
        Credentials::new("access", "secret"),
    )
    .unwrap();
    let tier = oss_testkit::TempDir::new("native-ann-disk-quantizers");
    let stage = tier.path().display().to_string();
    let boot = |server: &S3Server| boot_with_staging(server, Some(&stage));
    publish_directly(&boot(&server));
    // A wide beam: the graph of each index is built from whichever way the
    // writer threads split the bulks, so a beam of 10 sometimes misses the
    // vector itself on a one-bit quantizer; the beam reads no more objects
    // (docs/specs/native-ann AC-10), so the requests compared are unchanged.
    let query = json!({"size": 10, "query": {"knn": {"v": {
        "vector": vector(19), "k": 10, "method_parameters": {"ef_search": 400}
    }}}});
    let query = query.to_string();
    let mut seen: Vec<(String, Traffic, Traffic)> = Vec::new();
    for quantizer in [None, Some("bbq"), Some("nibble"), Some("int7")] {
        let label = quantizer.unwrap_or("default");
        let name = format!("disk-{label}");
        let node = boot(&server);
        create(&node, &name, quantizer);
        drop(node);
        let node = boot(&server);
        let before = Traffic::sample(&server);
        let cold = call(&node, "POST", &format!("/{name}/_search"), Some(&query));
        let cold_cost = before.since(&server);
        let before = Traffic::sample(&server);
        let warm = call(&node, "POST", &format!("/{name}/_search"), Some(&query));
        let warm_cost = before.since(&server);
        let hits = cold["hits"]["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 10, "{label}: {cold}");
        assert_eq!(
            hits[0]["_id"], "19",
            "{label}: the vector itself ranks first"
        );
        assert_eq!(cold["hits"]["hits"], warm["hits"]["hits"], "{label}");
        for cost in [&cold_cost, &warm_cost] {
            assert_eq!(cost.count(S3Op::List), 0, "{label}: {cost:?}");
            assert_eq!(cost.count(S3Op::Put), 0, "{label}: {cost:?}");
        }
        println!("disk_hnsw quantizer={label} cold={cold_cost:?} warm={warm_cost:?}");
        seen.push((label.to_owned(), cold_cost, warm_cost));
    }
    let (_, base_cold, base_warm) = &seen[0];
    for (label, cold, warm) in &seen {
        assert_eq!(
            cold.count(S3Op::Get),
            base_cold.count(S3Op::Get),
            "{label} cold"
        );
        assert_eq!(
            warm.count(S3Op::Get),
            base_warm.count(S3Op::Get),
            "{label} warm"
        );
    }
}
