//! docs/specs/ml-commons slice 3c-2: a local model registered by URL is an asynchronous task
//! that streams the file into chunk blobs.

use crate::support;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_ml::connector::Trusted;
use oss_node::ml_route::{Limits, Local, MlService, Outbound, Policy, routes};
use oss_node::notifications_route::{EgressPolicy, system_lookup};
use oss_rest::{Router, Server};
use serde_json::{Value, json};

const BUF: usize = 1 << 16;
const ML: &str = "/_plugins/_ml";
const BERT: &[u8] = include_bytes!("../../../../fixtures/ml-local/tiny-bert.zip");
/// SHA-256 of `tiny-bert.zip`.
const BERT_SHA: &str = "8474726775f80128a2280200c43f2437ff9ba2eabc20baad3e06fe541f206099";

/// What the fixture file server does with a request.
#[derive(Clone, Copy)]
enum Serve {
    /// The file, with its length.
    File,
    /// The file with no `Content-Length`.
    Unsized,
    /// Nothing, until released.
    Hold,
}

struct Files {
    port: u16,
    release: Arc<AtomicBool>,
    seen: Arc<AtomicUsize>,
}

fn files(mode: Serve) -> Files {
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let port = listener.local_addr().unwrap().port();
    let release = Arc::new(AtomicBool::new(false));
    let seen = Arc::new(AtomicUsize::new(0));
    let (flag, count) = (Arc::clone(&release), Arc::clone(&seen));
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (flag, count) = (Arc::clone(&flag), Arc::clone(&count));
            std::thread::spawn(move || {
                let mut stream = stream;
                let mut head = [0u8; 2048];
                let _ = stream.read(&mut head);
                count.fetch_add(1, Ordering::SeqCst);
                while matches!(mode, Serve::Hold) && !flag.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(20));
                }
                let length = match mode {
                    Serve::Unsized => String::new(),
                    _ => format!("Content-Length: {}\r\n", BERT.len()),
                };
                let head = format!("HTTP/1.1 200 OK\r\n{length}Connection: close\r\n\r\n");
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(BERT);
            });
        }
    });
    Files {
        port,
        release,
        seen,
    }
}

struct Rig {
    server: Server,
    store: Arc<Emulator>,
}

fn rig(port: u16, trusted_url: &str) -> Rig {
    let models = MemoryBudget::new(
        &BudgetConfig::new(1 << 30)
            .with_pool(Pool::Models, 4 << 20)
            .expect("fits"),
    );
    let local = Local::new(&models, Some("/opt/onnx/libonnxruntime.so".into()));
    let store = Arc::new(Emulator::new(1 << 28, 5));
    let blobs = Arc::clone(&store) as Arc<dyn BlobStore>;
    let policy = Policy {
        egress: EgressPolicy {
            allow_private: true,
            ports: vec![port],
            deny_hosts: Vec::new(),
        },
        allow_http: true,
    };
    let service = MlService::new(&blobs, "", BUF)
        .with_node_id("node-a")
        .with_local(local)
        .with_trusted_url(Trusted::parse(trusted_url).unwrap())
        .with_outbound(Outbound::new(system_lookup(), policy, Limits::default()));
    let router = routes(Router::new(), &Arc::new(service)).expect("routes");
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let budget = MemoryBudget::new(&support::budget_config());
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    Rig { server, store }
}

fn call(r: &Rig, method: &str, path: &str, body: Option<&Value>) -> support::Reply {
    let bytes = body.map(Value::to_string);
    support::request(
        r.server.local_addr(),
        method,
        &format!("{ML}/{path}"),
        bytes.as_deref().map(str::as_bytes),
    )
}

fn register(r: &Rig, port: u16, hash: &str) -> support::Reply {
    let body = json!({"name": "by-url", "version": "1.0.0", "model_format": "ONNX",
        "function_name": "TEXT_EMBEDDING", "url": format!("http://127.0.0.1:{port}/bert.zip"),
        "model_content_hash_value": hash,
        "model_config": {"model_type": "bert", "embedding_dimension": 3,
                         "framework_type": "sentence_transformers"}});
    call(r, "POST", "models/_register", Some(&body))
}

fn task_of(reply: &support::Reply) -> String {
    assert_eq!(reply.status, 200, "{}", reply.text());
    let out: Value = serde_json::from_str(&reply.text()).unwrap();
    assert_eq!(out["status"], "CREATED", "{out}");
    out["task_id"].as_str().unwrap().to_owned()
}

/// The task once it is no longer running.
fn finished(r: &Rig, task: &str) -> Value {
    let start = Instant::now();
    loop {
        let reply = call(r, "GET", &format!("tasks/{task}"), None);
        assert_eq!(reply.status, 200, "{}", reply.text());
        let t: Value = serde_json::from_str(&reply.text()).unwrap();
        if t["state"] != "RUNNING" && t["state"] != "CREATED" {
            return t;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "task still running: {t}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn a_model_registered_by_url_is_downloaded_in_a_task_and_ends_registered() {
    let fx = files(Serve::File);
    let r = rig(fx.port, r"^http://127\.0\.0\.1:\d+/.*$");
    let task = task_of(&register(&r, fx.port, BERT_SHA));
    let t = finished(&r, &task);
    assert_eq!(t["state"], "COMPLETED", "{t}");
    assert_eq!(t["task_type"], "REGISTER_MODEL");
    assert_eq!(t["function_name"], "TEXT_EMBEDDING");
    let id = t["model_id"].as_str().expect("the task names its model");
    let model: Value =
        serde_json::from_str(&call(&r, "GET", &format!("models/{id}"), None).text()).unwrap();
    assert_eq!(model["model_state"], "REGISTERED", "{model}");
    assert_eq!(model["model_content_size_in_bytes"], BERT.len());
    // One GET of the file, then one PUT a chunk; nothing lists.
    assert_eq!(fx.seen.load(Ordering::SeqCst), 1);
    assert_eq!(r.store.meter().count(S3Op::List), 0);
}

#[test]
fn a_url_the_trusted_pattern_does_not_name_fails_the_task_not_the_request() {
    let fx = files(Serve::File);
    let r = rig(fx.port, r"^https://models\.example/.*$");
    let t = finished(&r, &task_of(&register(&r, fx.port, BERT_SHA)));
    assert_eq!(t["state"], "FAILED", "{t}");
    assert!(t["error"].as_str().unwrap().contains("trusted"), "{t}");
    assert_eq!(fx.seen.load(Ordering::SeqCst), 0, "nothing was fetched");
}

#[test]
fn a_file_that_does_not_match_its_hash_fails_the_task_and_leaves_no_blob() {
    let fx = files(Serve::File);
    let r = rig(fx.port, r"^http://127\.0\.0\.1:\d+/.*$");
    let t = finished(&r, &task_of(&register(&r, fx.port, &"00".repeat(32))));
    assert_eq!(t["state"], "FAILED", "{t}");
    assert!(t["error"].as_str().unwrap().contains("hash"), "{t}");
    assert!(t.get("model_id").is_none_or(Value::is_null), "{t}");
    let puts = r.store.meter().count(S3Op::Put);
    let deletes = r.store.meter().count(S3Op::Delete);
    assert!(
        deletes >= 1 && deletes <= puts,
        "{deletes} deletes, {puts} puts"
    );
}

#[test]
fn a_response_with_no_length_fails_the_task() {
    let fx = files(Serve::Unsized);
    let r = rig(fx.port, r"^http://127\.0\.0\.1:\d+/.*$");
    let t = finished(&r, &task_of(&register(&r, fx.port, BERT_SHA)));
    assert_eq!(t["state"], "FAILED", "{t}");
    assert!(
        t["error"].as_str().unwrap().contains("Content-Length"),
        "{t}"
    );
}

#[test]
fn a_missing_hash_is_a_400_and_starts_no_task() {
    let fx = files(Serve::File);
    let r = rig(fx.port, r"^http://127\.0\.0\.1:\d+/.*$");
    let body = json!({"name": "m", "model_format": "ONNX", "function_name": "TEXT_EMBEDDING",
        "url": format!("http://127.0.0.1:{}/b.zip", fx.port), "version": "1"});
    let reply = call(&r, "POST", "models/_register", Some(&body));
    assert_eq!(reply.status, 400, "{}", reply.text());
    assert_eq!(fx.seen.load(Ordering::SeqCst), 0);
}

#[test]
fn the_thirty_third_running_task_is_refused_with_429() {
    let fx = files(Serve::Hold);
    let r = rig(fx.port, r"^http://127\.0\.0\.1:\d+/.*$");
    let tasks: Vec<String> = (0..32)
        .map(|_| task_of(&register(&r, fx.port, BERT_SHA)))
        .collect();
    let refused = register(&r, fx.port, BERT_SHA);
    assert_eq!(refused.status, 429, "{}", refused.text());
    fx.release.store(true, Ordering::SeqCst);
    for task in &tasks {
        assert_eq!(finished(&r, task)["state"], "COMPLETED");
    }
    // A slot is free again.
    assert_eq!(register(&r, fx.port, BERT_SHA).status, 200);
}
