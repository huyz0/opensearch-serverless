//! Native ANN migration costs through a booted node and the HTTP S3 emulator.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: the emulator meter is monotonic and the fixture is bounded.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;

use oss_blob::emulator::http::S3Server;
use oss_blob::s3::sigv4::Credentials;
use oss_blob::{BlobStore, Emulator, PooledStore, S3Op, Shared};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_node::boot::{Node, NodeConfig, start};
use serde_json::{Value, json};

use crate::support;

#[path = "boot_native_ann_cost/wal_mapping.rs"]
mod wal_mapping;

const DOCS: usize = 1536;
const DIM: usize = 32;

fn boot(server: &S3Server) -> Node {
    boot_with_staging(server, None)
}

fn boot_with_staging(server: &S3Server, tier: Option<&str>) -> Node {
    let endpoint = server.endpoint();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "ann",
                "OSS_TAIL_OVERLAY" => "false",
                "OSS_STORE" => "s3",
                "OSS_S3_ENDPOINT" => &endpoint,
                "OSS_S3_BUCKET" => "ann",
                "OSS_S3_REGION" => "us-east-1",
                "OSS_S3_ACCESS_KEY" => "access",
                "OSS_S3_SECRET_KEY" => "secret",
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                "OSS_PAGE_CACHE_DIR" => tier?,
                "OSS_PAGE_CACHE_BYTES" if tier.is_some() => "67108864",
                "OSS_DISK_HNSW_SPILL_BYTES" if tier.is_some() => "67108864",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .unwrap();
    start(&config).unwrap()
}

fn call(node: &Node, method: &str, path: &str, body: Option<&str>) -> Value {
    let reply = support::request(node.addr(), method, path, body.map(str::as_bytes));
    assert_eq!(reply.status, 200, "{method} {path}: {}", reply.text());
    serde_json::from_str(&reply.text()).unwrap()
}

#[derive(Debug)]
struct Traffic {
    requests: [u64; S3Op::ALL.len()],
    read: u64,
    written: u64,
}

impl Traffic {
    fn sample(server: &S3Server) -> Self {
        let meter = server.store().meter();
        Self {
            requests: S3Op::ALL.map(|op| meter.count(op)),
            read: meter.bytes_read(),
            written: meter.bytes_written(),
        }
    }

    fn since(&self, server: &S3Server) -> Self {
        let now = Self::sample(server);
        Self {
            requests: std::array::from_fn(|i| now.requests[i] - self.requests[i]),
            read: now.read - self.read,
            written: now.written - self.written,
        }
    }

    fn count(&self, op: S3Op) -> u64 {
        self.requests[S3Op::ALL.iter().position(|known| *known == op).unwrap()]
    }
}

fn vector(id: usize) -> Vec<f32> {
    (0..DIM)
        .map(|d| {
            let mixed = (id as u32).wrapping_mul(2654435761) ^ (d as u32).wrapping_mul(2246822519);
            ((mixed >> 16) as f32) / 65536.0
        })
        .collect()
}

fn create(node: &Node, name: &str, engine: &str, method: &str) {
    let mapping = json!({
        "settings": {"index.knn": true, "number_of_replicas": 0, "refresh_interval": "-1"},
        "mappings": {"properties": {"v": {
            "type": "knn_vector",
            "dimension": DIM,
            "method": {"engine": engine, "name": method, "space_type": "l2"}
        }}}
    });
    call(node, "PUT", &format!("/{name}"), Some(&mapping.to_string()));
}

fn create_in_space(node: &Node, name: &str, engine: &str, method: &str, space: &str) {
    let mapping = json!({
        "settings": {"index.knn": true, "number_of_replicas": 0, "refresh_interval": "-1"},
        "mappings": {"properties": {"v": {
            "type": "knn_vector",
            "dimension": DIM,
            "method": {"engine": engine, "name": method, "space_type": space}
        }}}
    });
    call(node, "PUT", &format!("/{name}"), Some(&mapping.to_string()));
}

fn load(node: &Node, name: &str, docs: usize) {
    let mut body = String::new();
    for id in 0..docs {
        body.push_str(&json!({"index": {"_index": name, "_id": id.to_string()}}).to_string());
        body.push('\n');
        body.push_str(&json!({"v": vector(id)}).to_string());
        body.push('\n');
    }
    let reply = support::request(
        node.addr(),
        "POST",
        "/_bulk?refresh=true",
        Some(body.as_bytes()),
    );
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert!(
        reply.text().contains("\"errors\":false"),
        "{}",
        reply.text()
    );
}

fn top(node: &Node, name: &str, k: usize) -> Vec<(String, f64)> {
    let query = json!({"size": k, "query": {"knn": {"v": {"vector": vector(7), "k": k}}}});
    let reply = call(
        node,
        "POST",
        &format!("/{name}/_search"),
        Some(&query.to_string()),
    );
    reply["hits"]["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| {
            (
                h["_id"].as_str().unwrap().to_owned(),
                h["_score"].as_f64().unwrap(),
            )
        })
        .collect()
}

#[test]
fn native_ann_cosine_and_inner_product_rank_and_score_like_lucene_hnsw() {
    let server = S3Server::start(
        Arc::new(Emulator::new(1 << 24, 19)),
        "ann",
        "us-east-1",
        Credentials::new("access", "secret"),
    )
    .unwrap();
    let tier = oss_testkit::TempDir::new("boot-native-ann-spaces");
    let node = boot_with_staging(&server, Some(&tier.path().display().to_string()));
    publish_directly(&node);
    for space in ["cosinesimil", "innerproduct"] {
        create_in_space(&node, &format!("plain-{space}"), "lucene", "hnsw", space);
        load(&node, &format!("plain-{space}"), 60);
        let expected = top(&node, &format!("plain-{space}"), 5);
        assert_eq!(expected.len(), 5);
        for method in ["ivf", "disk_hnsw"] {
            if method == "disk_hnsw" && !cfg!(unix) {
                continue;
            }
            let name = format!("{method}-{space}");
            create_in_space(&node, &name, "extended", method, space);
            load(&node, &name, 60);
            let got = top(&node, &name, 5);
            let ids = |hits: &[(String, f64)]| hits.iter().map(|h| h.0.clone()).collect::<Vec<_>>();
            assert_eq!(ids(&got), ids(&expected), "{name}");
            for (a, b) in got.iter().zip(&expected) {
                assert!((a.1 - b.1).abs() < 1e-4, "{name}: {a:?} vs {b:?}");
            }
        }
    }
}

fn create_grouped(node: &Node, name: &str, engine: &str, method: &str) {
    let mapping = json!({
        "settings": {"index.knn": true, "number_of_replicas": 0, "refresh_interval": "-1"},
        "mappings": {"properties": {
            "g": {"type": "integer"},
            "v": {"type": "knn_vector", "dimension": DIM,
                  "method": {"engine": engine, "name": method, "space_type": "l2"}}
        }}
    });
    call(node, "PUT", &format!("/{name}"), Some(&mapping.to_string()));
    let mut body = String::new();
    for id in 0..90 {
        body.push_str(&json!({"index": {"_index": name, "_id": id.to_string()}}).to_string());
        body.push('\n');
        body.push_str(&json!({"g": id % 3, "v": vector(id)}).to_string());
        body.push('\n');
    }
    let reply = support::request(
        node.addr(),
        "POST",
        "/_bulk?refresh=true",
        Some(body.as_bytes()),
    );
    assert_eq!(reply.status, 200, "{}", reply.text());
}

fn filtered(node: &Node, name: &str, filter: Value) -> Vec<String> {
    let query = json!({"size": 5, "query": {"knn": {"v": {
        "vector": vector(7), "k": 5, "filter": filter
    }}}});
    let reply = call(
        node,
        "POST",
        &format!("/{name}/_search"),
        Some(&query.to_string()),
    );
    reply["hits"]["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["_id"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn native_ann_knn_filter_returns_the_filtered_nearest_like_lucene_hnsw() {
    let server = S3Server::start(
        Arc::new(Emulator::new(1 << 24, 19)),
        "ann",
        "us-east-1",
        Credentials::new("access", "secret"),
    )
    .unwrap();
    let tier = oss_testkit::TempDir::new("boot-native-ann-filter");
    let node = boot_with_staging(&server, Some(&tier.path().display().to_string()));
    publish_directly(&node);
    create_grouped(&node, "plain", "lucene", "hnsw");
    for filter in [
        json!({"term": {"g": 1}}),
        json!({"range": {"g": {"gte": 2}}}),
        json!({"term": {"g": 9}}),
    ] {
        let expected = filtered(&node, "plain", filter.clone());
        for method in ["ivf", "disk_hnsw"] {
            if method == "disk_hnsw" && !cfg!(unix) {
                continue;
            }
            let name = format!("{method}-grouped");
            if filter == json!({"term": {"g": 1}}) {
                create_grouped(&node, &name, "extended", method);
            }
            assert_eq!(
                filtered(&node, &name, filter.clone()),
                expected,
                "{name} {filter}"
            );
        }
    }
}

fn publish_directly(node: &Node) {
    call(
        node,
        "PUT",
        "/_cluster/settings",
        Some(concat!(
            r#"{"persistent":{"serverless.wal.node_log.commits.staging":false,"#,
            r#""serverless.wal.node_log.commits.logged":false,"#,
            r#""serverless.wal.node_log.commits.open_from_logged":false}}"#,
        )),
    );
}

#[test]
fn native_ann_refuses_enabled_rescore() {
    let server = S3Server::start(
        Arc::new(Emulator::new(1 << 24, 19)),
        "ann",
        "us-east-1",
        Credentials::new("access", "secret"),
    )
    .unwrap();
    let node = boot(&server);
    create(&node, "native", "extended", "ivf");
    let document = json!({"v": vector(19)}).to_string();
    let reply = support::request(
        node.addr(),
        "PUT",
        "/native/_doc/19?refresh=true",
        Some(document.as_bytes()),
    );
    assert_eq!(reply.status, 201, "{}", reply.text());
    for (rescore, status) in [(json!(false), 200), (json!(true), 400), (json!({}), 400)] {
        let query = json!({"query": {"knn": {"v": {
            "vector": vector(19), "k": 1, "rescore": rescore
        }}}})
        .to_string();
        let reply = support::request(
            node.addr(),
            "POST",
            "/native/_search",
            Some(query.as_bytes()),
        );
        assert_eq!(reply.status, status, "{}", reply.text());
        if status == 400 {
            assert!(reply.text().contains("query_shard_exception"));
            assert!(
                reply
                    .text()
                    .contains("extended k-NN serves plain top-k only")
            );
        }
    }
}

#[test]
fn disk_hnsw_search_requires_a_local_quota_on_the_reader() {
    let server = S3Server::start(
        Arc::new(Emulator::new(1 << 24, 19)),
        "ann",
        "us-east-1",
        Credentials::new("access", "secret"),
    )
    .unwrap();
    // Refresh publishes a commit that survives a new reader process.
    publish_directly(&boot(&server));
    let node = boot(&server);
    create(&node, "native", "extended", "disk_hnsw");
    let document = json!({"v": vector(19)}).to_string();
    let reply = support::request(
        node.addr(),
        "PUT",
        "/native/_doc/19?refresh=true",
        Some(document.as_bytes()),
    );
    assert_eq!(reply.status, 201, "{}", reply.text());
    let query = json!({"query": {"knn": {"v": {"vector": vector(19), "k": 1}}}}).to_string();
    let reply = support::request(
        node.addr(),
        "POST",
        "/native/_search",
        Some(query.as_bytes()),
    );
    assert_eq!(reply.status, 400, "{}", reply.text());
    assert!(
        reply
            .text()
            .contains("Disk HNSW search requires serverless.page_cache.disk_hnsw_spill_bytes")
    );
    #[cfg(unix)]
    {
        drop(node);
        let tier = oss_testkit::TempDir::new("boot-native-ann-spill");
        let reader = boot_with_staging(&server, Some(&tier.path().display().to_string()));
        let result = call(&reader, "POST", "/native/_search", Some(&query));
        assert_eq!(result["hits"]["hits"][0]["_id"], "19");
    }
}

/// Count HTTP GETs that touch a staged payload in an immutable segment blob.
fn payload_reads(
    server: &S3Server,
    before: u64,
    files: &oss_reader::ShardFiles,
    suffix: &str,
) -> usize {
    let seen = server.seen();
    let count = usize::try_from(server.requests() - before).unwrap();
    assert!(count <= seen.len(), "S3 trace truncated during search");
    let staged: Vec<_> = files
        .names()
        .filter(|name| name.ends_with(suffix))
        .filter_map(|name| files.get(name))
        .map(|file| {
            let mut target = "/ann/".to_owned();
            oss_blob::s3::sigv4::uri_encode(file.key.as_bytes(), true, &mut target);
            (target, file)
        })
        .collect();
    assert!(!staged.is_empty(), "expected a published {suffix} file");
    let requests = &seen[seen.len() - count..];
    requests
        .iter()
        .filter(|request| {
            request.method == "GET"
                && staged.iter().any(|(target, file)| {
                    if &request.target != target {
                        return false;
                    }
                    let Some(range) = request.header("range") else {
                        return true;
                    };
                    let (first, last) = range
                        .strip_prefix("bytes=")
                        .unwrap()
                        .split_once('-')
                        .unwrap();
                    let first: u64 = first.parse().unwrap();
                    let last: u64 = last.parse().unwrap();
                    last >= file.offset && first < file.offset + file.length
                })
        })
        .count()
}

#[allow(clippy::print_stdout)]
fn verify_staging(server: &S3Server, dest: &str, files: &oss_reader::ShardFiles) {
    let tier = oss_testkit::TempDir::new("native-ann-staging-trace");
    let node = boot_with_staging(server, Some(&tier.path().display().to_string()));
    let path = format!("/{dest}/_search");
    let before = server.requests();
    let lexical = call(
        &node,
        "POST",
        &path,
        Some(r#"{"size":1,"_source":false,"query":{"match_all":{}}}"#),
    );
    assert_eq!(lexical["hits"]["hits"].as_array().unwrap().len(), 1);
    let reads =
        |before| [".dhc", ".dhn"].map(|suffix| payload_reads(server, before, files, suffix));
    let lexical_reads = reads(before);
    println!("{dest} lexical cold [codes, nodes]={lexical_reads:?}");
    if lexical_reads != [0, 0] {
        print_payload_trace(server, before, files);
    }
    assert_eq!(lexical_reads, [0, 0]);

    for (k, id) in [(10, 19), (100, 20)] {
        let query = json!({"query": {"knn": {"v": {"vector": vector(id), "k": k}}}, "size": k, "_source": false});
        let before = server.requests();
        let result = call(&node, "POST", &path, Some(&query.to_string()));
        assert_eq!(result["hits"]["hits"].as_array().unwrap().len(), k);
        let counts = reads(before);
        println!("{dest} k={k} [codes, nodes]={counts:?}");
        let expected = if k == 10 { [1, 1] } else { [0, 0] };
        if counts != expected {
            print_payload_trace(server, before, files);
        }
        assert_eq!(counts, expected, "payload reads for top-{k}");
    }
}

#[allow(clippy::print_stdout)]
fn print_payload_trace(server: &S3Server, before: u64, files: &oss_reader::ShardFiles) {
    let trace = server.seen();
    let len = usize::try_from(server.requests().saturating_sub(before)).unwrap();
    for request in trace.iter().skip(trace.len().saturating_sub(len)) {
        println!(
            "{} {} {:?}",
            request.method,
            request.target,
            request.header("range")
        );
    }
    for file in files
        .names()
        .filter(|name| name.ends_with(".dhc") || name.ends_with(".dhn"))
    {
        println!("{file}: {:?}", files.get(file));
    }
}

#[cfg(unix)]
#[test]
fn disk_hnsw_payloads_are_deferred_until_vector_search() {
    let emulator = Arc::new(Emulator::new(1 << 27, 19));
    let server = S3Server::start(
        emulator.clone(),
        "ann",
        "us-east-1",
        Credentials::new("access", "secret"),
    )
    .unwrap();
    publish_directly(&boot(&server));
    let node = boot(&server);
    create(&node, "native", "extended", "disk_hnsw");
    for batch in (0..DOCS).step_by(512) {
        let mut bulk = String::new();
        for id in batch..batch + 512 {
            use std::fmt::Write as _;
            writeln!(&mut bulk, "{}", json!({"index": {"_id": id.to_string()}})).unwrap();
            writeln!(&mut bulk, "{}", json!({"v": vector(id)})).unwrap();
        }
        let result = call(&node, "POST", "/native/_bulk", Some(&bulk));
        assert_eq!(result["errors"], false, "{result}");
    }
    call(&node, "POST", "/native/_refresh", None);
    drop(node);
    let budget = MemoryBudget::new(
        &BudgetConfig::new(1 << 20)
            .with_pool(Pool::Transport, 1 << 20)
            .unwrap(),
    );
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).unwrap();
    let inspect = PooledStore::new(Shared::new(emulator), buffers);
    let files = oss_reader::ShardFiles::open(&inspect, "", "native", 0).unwrap();
    verify_staging(&server, "native", &files);
}

#[test]
#[ignore = "prints actual reindex and cold/warm search requests from the S3 emulator"]
#[allow(clippy::print_stdout)]
fn native_ann_s3_cost() {
    if !cfg!(unix) {
        return;
    }
    let emulator = Arc::new(Emulator::new(1 << 28, 19));
    let server = S3Server::start(
        emulator.clone(),
        "ann",
        "us-east-1",
        Credentials::new("access", "secret"),
    )
    .unwrap();
    let budget = MemoryBudget::new(
        &BudgetConfig::new(1 << 20)
            .with_pool(Pool::Transport, 1 << 20)
            .unwrap(),
    );
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).unwrap();
    let inspect = PooledStore::new(Shared::new(emulator), buffers);
    println!(
        "docs={DOCS} dim={DIM} S3Ops={:?} demand_paging={}",
        S3Op::ALL,
        lucene_store::page_cache::demand_paging_available()
    );
    // A refreshed source and target must survive the cold-node restart.
    publish_directly(&boot(&server));
    let query = json!({"query": {"knn": {"v": {"vector": vector(19), "k": 10}}}, "size": 10});
    let query = query.to_string();
    // Reindex logs each document, and the emulator shares I/O with test builds.
    let client: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(600)))
        .build()
        .into();
    for (engine, method) in [
        ("lucene", "hnsw"),
        ("extended", "ivf"),
        ("extended", "disk_hnsw"),
    ] {
        let src = format!("src-{method}");
        let dest = format!("dest-{method}");
        let tier = oss_testkit::TempDir::new("native-ann-cost-tier");
        let tier_path = tier.path().display().to_string();
        let stage = (method == "disk_hnsw").then_some(tier_path.as_str());
        let node = boot(&server);
        create(&node, &src, "lucene", "hnsw");
        create(&node, &dest, engine, method);
        for batch in (0..DOCS).step_by(512) {
            let mut bulk = String::new();
            for id in batch..batch + 512 {
                use std::fmt::Write as _;
                writeln!(&mut bulk, "{}", json!({"index": {"_id": id.to_string()}})).unwrap();
                writeln!(&mut bulk, "{}", json!({"v":vector(id)})).unwrap();
            }
            let result = call(&node, "POST", &format!("/{src}/_bulk"), Some(&bulk));
            assert_eq!(result["errors"], false, "{result}");
        }
        call(&node, "POST", &format!("/{src}/_refresh"), None);
        println!("{method} source published");
        let reindex = json!({"source": {"index": src}, "dest": {"index": dest}});
        let before = Traffic::sample(&server);
        let mut reply = client
            .post(format!("http://{}/_reindex", node.addr()))
            .header("content-type", "application/json")
            .send(reindex.to_string())
            .unwrap();
        let reply: Value =
            serde_json::from_str(&reply.body_mut().read_to_string().unwrap()).unwrap();
        let copy = before.since(&server);
        assert_eq!(reply["created"], DOCS, "{reply}");
        assert!(copy.read > 0 && copy.written > 0, "{copy:?}");
        let before = Traffic::sample(&server);
        call(&node, "POST", &format!("/{dest}/_refresh"), None);
        let refresh = before.since(&server);
        let files = oss_reader::ShardFiles::open(&inspect, "", &dest, 0).unwrap();
        // Inspect the published format outside the traffic windows. Small
        // segments can carry a native mapping while searching raw vectors.
        for suffix in match method {
            "ivf" => &[".ivm", ".ivp", ".ivv"][..],
            "disk_hnsw" => &[".dhm", ".dhc", ".dhn"][..],
            _ => &[][..],
        } {
            assert!(
                files.names().any(|name| name.ends_with(suffix)),
                "{method}: {suffix}"
            );
        }
        drop(node);
        let node = boot_with_staging(&server, stage);
        let before = Traffic::sample(&server);
        let cold = call(&node, "POST", &format!("/{dest}/_search"), Some(&query));
        let cold_cost = before.since(&server);
        assert_eq!(cold["hits"]["hits"].as_array().unwrap().len(), 10, "{cold}");
        let before = Traffic::sample(&server);
        let warm = call(&node, "POST", &format!("/{dest}/_search"), Some(&query));
        let warm_cost = before.since(&server);
        assert_eq!(cold["hits"]["hits"], warm["hits"]["hits"]);
        for cost in [&cold_cost, &warm_cost] {
            assert_eq!(cost.count(S3Op::List), 0, "{cost:?}");
            assert_eq!(cost.count(S3Op::Put), 0, "{cost:?}");
        }
        println!(
            "{method} reindex={copy:?} refresh={refresh:?} cold={cold_cost:?} warm={warm_cost:?}"
        );
        drop(node);
        if method == "disk_hnsw" {
            verify_staging(&server, &dest, &files);
        }
    }
}
