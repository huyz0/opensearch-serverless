//! The release routes over a scripted stock cluster and an emulated store:
//! a release runs from start to the catalog create, its record is read
//! back, and a repeat is refused while it runs or resumed after.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use oss_blob::{BlobStore, Emulator};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_meta::{ChangeStripes, ClusterConfig, DeleteMode, DescriptorStore};
use oss_rest::{Router, Server, ServerConfig};

use super::*;

#[path = "route_java.rs"]
mod stub;
use stub::java;

struct Settings(BTreeMap<&'static str, String>);

impl oss_types::settings::Source for Settings {
    fn value(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }
}

struct Node {
    store: Arc<dyn BlobStore>,
    upstream: Arc<Upstream>,
    server: Server,
    service: Arc<Releases>,
    _budget: MemoryBudget,
}

fn node() -> Node {
    node_as(crate::plugin_proxy::divert::identity::Identity::none())
}

/// A route node asking the stock cluster as `identity`.
fn node_as(identity: crate::plugin_proxy::divert::identity::Identity) -> Node {
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 24, 3));
    let config = ClusterConfig::new(Arc::clone(&store), "stock/").expect("base");
    let mut buf = vec![0_u8; 1 << 20];
    let first = config.read(&mut buf).expect("read");
    config
        .set_once(
            crate::settings::formed::FORMED,
            "blob+stock",
            first,
            &mut buf,
        )
        .expect("formed");
    let descriptors = || DescriptorStore::new(Arc::clone(&store), "own/", DeleteMode::Conditional);
    let clock: oss_meta::PitClock = Arc::new(|| 7);
    let indices = Arc::new(IndexService::new(
        descriptors().expect("descriptors"),
        clock,
        1 << 16,
    ));
    let budget = MemoryBudget::new(
        &BudgetConfig::new(1 << 28)
            .with_pool(Pool::RequestBodies, 64 << 20)
            .expect("pool"),
    );
    let upstream = Arc::new(Upstream::default());
    let own = identity.own(CONNECT, TIMEOUT);
    upstream.identity.set(Arc::new(identity)).expect("unset");
    let router = crate::plugin_proxy::divert::mount(
        Router::new(),
        &upstream,
        (
            descriptors().expect("descriptors"),
            ChangeStripes::new(Arc::clone(&store), "own/").expect("stripes"),
        ),
        Duration::from_secs(1),
        1 << 20,
    );
    let (settings, deletes) = local_services(&store);
    let service = Arc::new(Releases {
        upstream: Arc::clone(&upstream),
        indices,
        settings,
        deletes,
        store: Arc::clone(&store),
        base: "own/".to_owned(),
        runner: "n1/p1".to_owned(),
        window: Duration::from_secs(5),
        sleep: |_| {},
        budget: budget.clone(),
        agent: own,
        running: Mutex::default(),
        ended: Mutex::default(),
    });
    let router = routes(router, Arc::clone(&service)).expect("routes");
    let server = Server::start(
        TcpListener::bind("127.0.0.1:0").expect("listener"),
        ServerConfig {
            workers: 2,
            body_buffers: 2,
            max_connections: 4,
            ..Default::default()
        },
        router,
        &budget,
    )
    .expect("server");
    Node {
        store,
        upstream,
        server,
        service,
        _budget: budget,
    }
}

/// The settings and delete services over the catalog of `own/`.
fn local_services(store: &Arc<dyn BlobStore>) -> (Arc<SettingsService>, Arc<DeleteService>) {
    let descriptors = DescriptorStore::new(Arc::clone(store), "own/", DeleteMode::Conditional);
    let settings = SettingsService::new(descriptors.expect("descriptors"), 1 << 16, false);
    let deletes = DeleteService::new(
        (&crate::meta_registers::MetaRegisters::default(), store),
        "own/",
        DeleteMode::Conditional,
        Arc::new(|| 7),
        Arc::new(crate::index_delete::NoSnapshots),
        1 << 16,
        8,
    );
    (Arc::new(settings), Arc::new(deletes.expect("deletes")))
}

fn set(node: &Node, origin: &str, base: &str) {
    node.upstream.apply(&Settings(
        [
            ("serverless.stock.upstream", origin.to_owned()),
            ("serverless.stock.base", base.to_owned()),
        ]
        .into(),
    ));
}

/// What the node sends until it closes the connection.
fn read_all(socket: &mut TcpStream) -> String {
    let mut got = Vec::new();
    let mut buf = [0u8; 4096];
    while let Ok(n) = socket.read(&mut buf) {
        if n == 0 {
            break;
        }
        got.extend_from_slice(&buf[..n]);
    }
    String::from_utf8_lossy(&got).into_owned()
}

/// Sends `method path` with credentials: the status and the body.
fn send(node: &Node, method: &str, path: &str) -> (u16, String) {
    let mut socket = TcpStream::connect(node.server.local_addr()).expect("connect");
    let raw = format!(
        "{method} {path} HTTP/1.1\r\nAuthorization: Basic dTpw\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    socket.write_all(raw.as_bytes()).expect("write");
    let got = read_all(&mut socket);
    let status = got
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let body = got.split("\r\n\r\n").nth(1).unwrap_or("").to_owned();
    (status, body)
}

const STARTED_EMPTY: &str = r#"[{"shard":"0","prirep":"p","state":"STARTED","docs":"0"}]"#;

#[test]
fn nothing_is_released_without_an_upstream_and_a_stock_base() {
    let node = node();
    let (status, body) = send(&node, "POST", "/logs/_serverless/release");
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("serverless.stock.upstream"), "{body}");
    let java = java(STARTED_EMPTY);
    set(&node, &java.origin, "");
    let (status, body) = send(&node, "POST", "/logs/_serverless/release");
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("serverless.stock.base"), "{body}");
    set(&node, &java.origin, "plain/");
    let (status, body) = send(&node, "POST", "/logs/_serverless/release");
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("no stock cluster"), "{body}");
    let (status, body) = send(&node, "GET", "/logs/_serverless/release");
    assert_eq!(status, 404, "{body}");
    assert!(
        java.seen
            .lock()
            .unwrap()
            .iter()
            .all(|l| l.starts_with("GET /_nodes")),
        "Java is asked nothing of the index: {:?}",
        java.seen.lock().unwrap()
    );
    assert!(
        node.service.running.lock().unwrap().is_empty(),
        "no place kept"
    );
}

#[test]
fn a_release_runs_to_the_catalog_create_sending_java_no_credentials() {
    let node = node();
    let java = java(STARTED_EMPTY);
    set(&node, &java.origin, "stock/");
    // The fence refused: the release stops created, keeping why.
    java.refuse_fence.store(true, Ordering::SeqCst);
    let (status, body) = send(
        &node,
        "POST",
        "/logs/_serverless/release?wait_for_completion=true",
    );
    assert_eq!(status, 503, "{body}");
    assert!(body.contains(r#""ended":"stuck""#), "{body}");
    assert!(body.contains("fence"), "{body}");
    let mut scratch = crate::doc_route::scratch::Detached::new(node.service.budget.clone());
    assert_eq!(
        node.service
            .indices
            .held_uuid(&mut scratch, "logs")
            .expect("read"),
        Some("Uu1".to_owned()),
        "created under Java's uuid"
    );
    let (status, body) = send(&node, "GET", "/logs/_serverless/release");
    assert_eq!(status, 200, "{body}");
    assert!(body.contains(r#""step":"created""#), "{body}");
    assert!(body.contains(r#""stuck":"#), "{body}");
    let seen = java.seen.lock().unwrap().clone();
    let marked = seen
        .iter()
        .filter(|l| l.starts_with("PUT /logs/_settings") && l.contains("oss_release"))
        .count();
    assert_eq!(marked, 2, "marked, then cleared: {seen:?}");
    assert!(seen.iter().any(|l| l.starts_with("PUT /logs/_block/write")));
    assert!(!seen.iter().any(|l| l == "credentials"), "{seen:?}");
    assert!(
        record::read(node.store.as_ref(), "own/", "logs")
            .expect("read")
            .is_some_and(|r| r.runner == "n1/p1")
    );
    // A repeat finds the record: this process no longer runs it, so it
    // takes it over at once and runs the last steps. It reads the base it
    // recorded, whatever the setting says now.
    java.refuse_fence.store(false, Ordering::SeqCst);
    set(&node, &java.origin, "");
    let (status, body) = send(
        &node,
        "POST",
        "/logs/_serverless/release?wait_for_completion=true",
    );
    assert_eq!(status, 200, "{body}");
    assert!(body.contains(r#""ended":"released""#), "{body}");
    assert!(
        record::read(node.store.as_ref(), "own/", "logs")
            .expect("read")
            .is_none()
    );
    assert_eq!(
        node.service
            .settings
            .index_setting("logs", "index.blocks.write")
            .expect("read"),
        None,
        "this cluster's block is lifted"
    );
    let seen = java.seen.lock().unwrap().clone();
    let at = |prefix: &str| {
        seen.iter()
            .position(|l| l.starts_with(prefix))
            .unwrap_or_else(|| panic!("{prefix}: {seen:?}"))
    };
    let put = at("PUT /_index_template/oss-release-logs-");
    assert!(put < at("POST /_index_template/_simulate_index/logs"));
    assert!(put < at("DELETE /logs?cluster_manager_timeout=30s"));
    assert!(
        at("DELETE /logs?cluster_manager_timeout=30s")
            < at("DELETE /_index_template/oss-release-logs-")
    );
    let (status, body) = send(&node, "GET", "/logs/_serverless/release");
    assert_eq!(status, 200, "{body}");
    assert!(body.contains(r#""ended":"released""#), "{body}");
}

#[test]
fn a_refused_release_records_nothing_and_names_every_reason() {
    let node = node();
    let java = java(r#"[{"shard":"0","prirep":"p","state":"INITIALIZING","docs":null}]"#);
    set(&node, &java.origin, "stock/");
    let (status, body) = send(
        &node,
        "POST",
        "/logs/_serverless/release?wait_for_completion=true",
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("primary not started"), "{body}");
    assert!(
        record::read(node.store.as_ref(), "own/", "logs")
            .expect("read")
            .is_none()
    );
    assert!(
        java.seen
            .lock()
            .unwrap()
            .iter()
            .all(|l| !l.starts_with("PUT")),
        "Java is changed in nothing"
    );
}

#[test]
fn a_release_another_runner_holds_is_refused_until_its_claim_runs_out() {
    let node = node();
    let java = java(STARTED_EMPTY);
    set(&node, &java.origin, "stock/");
    java.refuse_fence.store(true, Ordering::SeqCst);
    let (status, body) = send(&node, "POST", "/logs/_serverless/release");
    assert_eq!(status, 202, "{body}");
    assert!(body.contains(r#""step":"planned""#), "{body}");
    // Wait for the background run to end.
    for _ in 0..200 {
        if node.service.running.lock().unwrap().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let (status, body) = send(&node, "GET", "/logs/_serverless/release");
    assert_eq!(status, 200, "{body}");
    assert!(body.contains(r#""step":"created""#), "{body}");
    // Another process of the node: the claim still runs.
    let other = Releases {
        upstream: Arc::clone(&node.upstream),
        indices: Arc::clone(&node.service.indices),
        settings: Arc::clone(&node.service.settings),
        deletes: Arc::clone(&node.service.deletes),
        store: Arc::clone(&node.store),
        base: "own/".to_owned(),
        runner: "n2/p2".to_owned(),
        window: Duration::from_secs(5),
        sleep: |_| {},
        budget: node.service.budget.clone(),
        agent: crate::plugin_proxy::divert::identity::Identity::none().own(CONNECT, TIMEOUT),
        running: Mutex::default(),
        ended: Mutex::default(),
    };
    let other = Arc::new(other);
    let router = routes(Router::new(), Arc::clone(&other)).expect("routes");
    let server = Server::start(
        TcpListener::bind("127.0.0.1:0").expect("listener"),
        ServerConfig::default(),
        router,
        &node.service.budget,
    )
    .expect("server");
    let mut socket = TcpStream::connect(server.local_addr()).expect("connect");
    socket
        .write_all(b"POST /logs/_serverless/release HTTP/1.1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        .expect("write");
    let got = read_all(&mut socket);
    assert!(got.starts_with("HTTP/1.1 409"), "{got}");
    assert!(got.contains("n1/p1"), "{got}");
}

#[test]
fn a_shard_left_here_is_reclaimed_before_the_release_starts() {
    let node = node();
    let java = java(STARTED_EMPTY);
    set(&node, &java.origin, "stock/");
    let at = oss_format::ShardRef {
        index: "logs",
        uuid: "Uu1",
        shard: 0,
    };
    let key = at.manifest_key("own/").expect("key");
    // A landing left by a lapsed runner of a release given up since.
    node.store.create_register(&key, b"{}").expect("planted");
    let (status, body) = send(
        &node,
        "POST",
        "/logs/_serverless/release?wait_for_completion=true",
    );
    assert_eq!(status, 200, "{body}");
    assert!(body.contains(r#""ended":"released""#), "{body}");
    let mut buf = vec![0u8; 4096];
    assert!(
        node.store
            .read_register(&key, &mut buf)
            .expect("read")
            .is_none(),
        "the stale manifest is gone; the stock base never published the shard"
    );
}

#[test]
fn a_copy_finding_a_manifest_here_reclaims_it_and_copies_again() {
    use super::super::ports::Local;
    let node = node();
    let at = oss_format::ShardRef {
        index: "logs",
        uuid: "Uu1",
        shard: 0,
    };
    let key = at.manifest_key("own/").expect("key");
    node.store.create_register(&key, b"{}").expect("planted");
    let source = StockSource::open(Arc::clone(&node.store), "own/", "stock/").expect("source");
    let here = super::super::local::Here {
        indices: &node.service.indices,
        settings: &node.service.settings,
        deletes: &node.service.deletes,
        source: &source,
        budget: &node.service.budget,
    };
    assert!(here.left_over("logs", "Uu1", 1).expect("looks"));
    let landed = here
        .copy("stock/", ("logs", "Uu1", 0), &|| false)
        .expect("copied");
    assert!(!landed, "the stock base never published the shard");
    let mut buf = vec![0u8; 4096];
    assert!(
        node.store
            .read_register(&key, &mut buf)
            .expect("read")
            .is_none()
    );
    assert!(!here.left_over("logs", "Uu1", 1).expect("looks"));
    let other = here
        .copy("elsewhere/", ("logs", "Uu1", 0), &|| false)
        .expect_err("another base");
    assert!(other.contains("serverless.stock.base"), "{other}");
}

#[test]
fn a_release_asks_java_as_the_route_node_on_every_call() {
    let basic = std::env::temp_dir().join(format!("oss-release-basic-{}", std::process::id()));
    std::fs::write(&basic, "route:s3cret").expect("basic");
    let identity = crate::plugin_proxy::divert::identity::Identity::load(
        &crate::assemble::StockIdentityFiles {
            basic: Some(basic.clone()),
            ..Default::default()
        },
    )
    .expect("identity");
    let _ = std::fs::remove_file(&basic);
    let node = node_as(identity);
    let java = java(STARTED_EMPTY);
    set(&node, &java.origin, "stock/");
    java.refuse_fence.store(true, Ordering::SeqCst);
    let (status, body) = send(
        &node,
        "POST",
        "/logs/_serverless/release?wait_for_completion=true",
    );
    assert_eq!(status, 503, "{body}");
    let seen = java.seen.lock().unwrap().clone();
    let asked = seen.iter().filter(|l| *l != "credentials").count();
    let carried = seen.iter().filter(|l| *l == "credentials").count();
    assert!(asked > 5, "{seen:?}");
    assert_eq!(
        carried, asked,
        "every call carries the route node's: {seen:?}"
    );
}
