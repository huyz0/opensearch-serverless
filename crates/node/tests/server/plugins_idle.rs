//! docs/specs/plugin-system AC-12, AC-19: a booted node whose policy names a
//! gRPC plugin makes one `Describe` call at start and then, idle, neither a
//! blob request nor a request to the plugin, counted by the meter of an
//! in-process S3 emulator and by the plugin's own counter; with a native and a
//! WASM plugin loaded beside it, start reads the one module and idle adds
//! nothing.

#![cfg(all(
    feature = "reader",
    feature = "writer",
    feature = "coordinator",
    feature = "plugins-grpc"
))]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use oss_blob::emulator::http::S3Server;
use oss_blob::s3::sigv4::Credentials;
use oss_blob::{BlobStore, Emulator, S3Op};
use oss_ext_grpc::wire::{DESCRIBE_PATH, encode_call_response, encode_describe_response, frame};
use oss_node::boot::{Node, NodeConfig, start};

use oss_testkit::budget;

use super::boot_grpc::rest;

const BUCKET: &str = "pluginidle";
const REGION: &str = "us-east-1";
const ACCESS: &str = "idleaccess";
const SECRET: &str = "idlesecret";

/// Connections and requests the plugin process has seen.
#[derive(Default)]
struct Seen {
    connections: AtomicUsize,
    requests: AtomicUsize,
}

/// A plugin process on a Unix socket that answers `Describe` and counts.
fn plugin(path: &std::path::Path) -> Arc<Seen> {
    let _ = std::fs::remove_file(path);
    let seen = Arc::new(Seen::default());
    let (p, s) = (path.to_owned(), Arc::clone(&seen));
    let (up_tx, up_rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async move {
            let listener = tokio::net::UnixListener::bind(&p).expect("bind");
            up_tx.send(()).expect("up");
            loop {
                let (stream, _) = listener.accept().await.expect("accept");
                s.connections.fetch_add(1, Ordering::SeqCst);
                let s = Arc::clone(&s);
                tokio::spawn(async move {
                    let Ok(mut conn) = h2::server::handshake(stream).await else {
                        return;
                    };
                    while let Some(Ok((request, mut respond))) = conn.accept().await {
                        s.requests.fetch_add(1, Ordering::SeqCst);
                        let answer = if request.uri().path() == DESCRIBE_PATH {
                            encode_describe_response(
                                br#"{"plugin":{"id":"idle","version":"1.0.0","api":"1.0"},"points":[{"name":"rest","version":1}]}"#,
                            )
                        } else {
                            encode_call_response(0, b"", b"")
                        };
                        let response = http::Response::builder()
                            .status(200)
                            .header("content-type", "application/grpc")
                            .body(())
                            .expect("response");
                        let Ok(mut send) = respond.send_response(response, false) else {
                            continue;
                        };
                        let _ = send.send_data(Bytes::from(frame(&answer)), false);
                        let mut trailers = http::HeaderMap::new();
                        trailers.insert("grpc-status", "0".parse().expect("value"));
                        let _ = send.send_trailers(trailers);
                    }
                });
            }
        });
    });
    up_rx.recv().expect("plugin up");
    seen
}

fn boot(endpoint: &str, policy: &str) -> Node {
    crate::support::no_lone_change_hook();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "s3",
                "OSS_S3_ENDPOINT" => endpoint,
                "OSS_S3_BUCKET" => BUCKET,
                "OSS_S3_REGION" => REGION,
                "OSS_S3_ACCESS_KEY" => ACCESS,
                "OSS_S3_SECRET_KEY" => SECRET,
                // A lease renewal inside the measured window is two PUTs no plugin made.
                "OSS_LEASE_TTL_MS" => "3600000",
                "OSS_INDEX_CONFIRM_MS" => "3600000",
                "OSS_EXTENSIONS_PERCENT" => "20",
                "OSS_PLUGINS" => policy,
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

/// The status route's `state` of plugin `id`, or null when it is not listed.
fn state_of(body: &serde_json::Value, id: &str) -> serde_json::Value {
    body["plugins"]
        .as_array()
        .and_then(|l| l.iter().find(|p| p["id"] == id))
        .map_or(serde_json::Value::Null, |p| p["state"].clone())
}

fn counts(server: &S3Server) -> Vec<u64> {
    S3Op::ALL
        .iter()
        .map(|op| server.store().meter().count(*op))
        .collect()
}

/// Waits until the node has made no blob request for `idle`.
fn quiet(server: &S3Server, idle: Duration) {
    const STEP: Duration = Duration::from_millis(50);
    let mut last = counts(server);
    let mut still = Duration::ZERO;
    while still < idle {
        std::thread::sleep(STEP);
        let now = counts(server);
        still = if now == last {
            still.saturating_add(STEP)
        } else {
            Duration::ZERO
        };
        last = now;
    }
}

// AC-12, AC-19: one Describe at start; idle, no blob request and no request to the plugin.
#[test]
fn an_idle_node_with_a_grpc_plugin_makes_no_request_of_any_kind() {
    let server = S3Server::start(
        Arc::new(Emulator::new(1 << 28, 9)),
        BUCKET,
        REGION,
        Credentials::new(ACCESS, SECRET),
    )
    .expect("the S3 front end");
    let socket = std::env::temp_dir().join(format!("oss-plugins-idle-{}.sock", std::process::id()));
    let seen = plugin(&socket);
    let policy = format!(
        r#"{{"plugins":[{{"id":"idle","tier":"grpc","socket":"{}"}}]}}"#,
        socket.display()
    );
    let node = boot(&server.endpoint(), &policy);
    let (status, body) = rest(&node, "GET", "/_plugins/_serverless/plugins", None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(state_of(&body, "idle"), "ready", "{body}");
    assert_eq!(
        seen.requests.load(Ordering::SeqCst),
        1,
        "one Describe, the only request a load makes"
    );
    quiet(&server, Duration::from_millis(250));
    let (blob_before, plugin_before) = (counts(&server), seen.requests.load(Ordering::SeqCst));
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(counts(&server), blob_before, "no blob request while idle");
    assert_eq!(
        seen.requests.load(Ordering::SeqCst),
        plugin_before,
        "no request to the plugin while idle"
    );
    assert_eq!(
        seen.connections.load(Ordering::SeqCst),
        1,
        "the one connection is kept, none reopened"
    );
    drop(node);
}

/// The fixture library, built once with the profile this test was built with.
#[cfg(feature = "plugins-native")]
fn library() -> std::path::PathBuf {
    // A plain `cargo build` puts the fixture in the target directory's dev
    // profile; the test binary's own path depends on Cargo's build layout.
    let target = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .parent()
        .expect("target dir")
        .to_path_buf();
    let profile = target.join("debug");
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let status = std::process::Command::new(cargo)
        .args(["build", "-p", "oss-plugin-echo", "--target-dir"])
        .arg(&target)
        .status()
        .expect("cargo runs");
    assert!(status.success(), "the fixture library builds");
    profile.join("liboss_plugin_echo.so")
}

/// A WASM module that declares one route and answers every call with nothing.
#[cfg(feature = "plugins-native")]
fn module() -> Vec<u8> {
    let d = r#"{"name":"idlewasm","version":"1.0.0","abi":"1.0","io_bytes":4096,"max_concurrent_calls":4,"points":[{"id":"rest","version":"1.0.0"}],"plugin":{"api":"1.0","capabilities":["search","log"],"routes":[{"method":"POST","path":"/_plugins/idlewasm/{word}","action":"echo"}]}}"#;
    let escaped: String = d.bytes().map(|b| format!("\\{b:02x}")).collect();
    wat::parse_str(format!(
        r#"(module
  (memory (export "memory") 4)
  (data (i32.const 0) "{escaped}")
  (func (export "oss_abi_version") (result i32) (i32.const 65536))
  (func (export "oss_describe") (result i32)
    (memory.copy (i32.const 131072) (i32.const 0) (i32.const {n})) (i32.const {n}))
  (func (export "oss_input_region") (result i32) (i32.const 65536))
  (func (export "oss_output_region") (result i32) (i32.const 131072))
  (func (export "oss_result_len") (result i32) (i32.const 0))
  (func (export "oss_call") (param i32 i32 i32) (result i32) (i32.const 0)))"#,
        n = d.len()
    ))
    .expect("valid WAT")
}

/// Every request a node booted with `policy` makes until it is quiet.
#[cfg(feature = "plugins-native")]
fn start_requests(policy: &str) -> Vec<u64> {
    let server = S3Server::start(
        Arc::new(Emulator::new(1 << 28, 9)),
        BUCKET,
        REGION,
        Credentials::new(ACCESS, SECRET),
    )
    .expect("the S3 front end");
    let before = counts(&server);
    let node = boot(&server.endpoint(), policy);
    let (status, body) = rest(&node, "GET", "/_plugins/_serverless/plugins", None);
    assert_eq!(status, 200, "{body}");
    quiet(&server, Duration::from_millis(250));
    let after = counts(&server);
    drop(node);
    after
        .iter()
        .zip(before)
        .map(|(a, b)| a.saturating_sub(b))
        .collect()
}

// The empty registry: a node whose policy names no plugin makes the same
// requests at start as one with a gRPC plugin, whose load is one Describe and
// no blob request.
#[cfg(feature = "plugins-native")]
#[test]
fn an_empty_policy_and_a_grpc_plugin_make_the_same_requests_at_start() {
    let socket =
        std::env::temp_dir().join(format!("oss-plugins-idle-one-{}.sock", std::process::id()));
    let _seen = plugin(&socket);
    let grpc = format!(
        r#"{{"plugins":[{{"id":"idle","tier":"grpc","socket":"{}"}}]}}"#,
        socket.display()
    );
    assert_eq!(start_requests(r#"{"plugins":[]}"#), start_requests(&grpc));
}

#[cfg(feature = "plugins-native")]
fn get_op() -> usize {
    S3Op::ALL
        .iter()
        .position(|op| *op == S3Op::Get)
        .expect("GET is metered")
}

// AC-12: a native, a WASM and a gRPC plugin loaded; start reads the one module
// and makes one Describe, and idle adds no blob request and no plugin request.
#[cfg(feature = "plugins-native")]
#[test]
fn an_idle_node_with_a_plugin_of_every_tier_makes_no_request_of_any_kind() {
    use oss_node::extension_store::{hash_of, write_once};
    let emulator = Arc::new(Emulator::new(1 << 28, 9));
    let wasm = module();
    let wasm_hash = hash_of(&wasm);
    write_once(&*emulator, "", &wasm_hash, &wasm).expect("the module is stored");
    let server = S3Server::start(
        Arc::clone(&emulator),
        BUCKET,
        REGION,
        Credentials::new(ACCESS, SECRET),
    )
    .expect("the S3 front end");
    let socket =
        std::env::temp_dir().join(format!("oss-plugins-idle-all-{}.sock", std::process::id()));
    let seen = plugin(&socket);
    let lib = library();
    let lib_hash =
        oss_ext_native::trust::hash_reader(std::fs::File::open(&lib).expect("open")).expect("hash");
    let policy = format!(
        r#"{{"plugins":[{{"id":"idle","tier":"grpc","socket":"{}"}},{{"id":"idlewasm","tier":"wasm","sha256":"{wasm_hash}","grants":["search","log"]}},{{"id":"echolib","tier":"native","library":"{}","sha256":"{lib_hash}","allow_unmetered":true}}]}}"#,
        socket.display(),
        lib.display()
    );
    let gets = |s: &S3Server| s.store().meter().count(S3Op::Get);
    let before_start = gets(&server);
    let node = boot(&server.endpoint(), &policy);
    let (status, body) = rest(&node, "GET", "/_plugins/_serverless/plugins", None);
    assert_eq!(status, 200, "{body}");
    for id in ["idle", "idlewasm", "echolib"] {
        assert_eq!(state_of(&body, id), "ready", "{id}: {body}");
    }
    assert_eq!(seen.requests.load(Ordering::SeqCst), 1, "one Describe");
    quiet(&server, Duration::from_millis(250));
    let start_reads = gets(&server).saturating_sub(before_start);
    let module_reads = start_reads.saturating_sub(start_requests(r#"{"plugins":[]}"#)[get_op()]);
    budget::check(
        "plugins.load.requests",
        module_reads,
        "the GETs a native, a WASM and a gRPC plugin add to a node's start",
    );
    let (blob_before, plugin_before) = (counts(&server), seen.requests.load(Ordering::SeqCst));
    let (status, body) = rest(&node, "GET", "/_plugins/_serverless/plugins", None);
    assert_eq!(status, 200, "{body}");
    let wasm = body["plugins"]
        .as_array()
        .and_then(|plugins| plugins.iter().find(|p| p["id"] == "idlewasm"))
        .expect("the WASM plugin is listed");
    assert_eq!(
        wasm["capabilities"],
        serde_json::json!([
            {"name": "search", "implemented": true},
            {"name": "log", "implemented": true}
        ])
    );
    assert_eq!(counts(&server), blob_before, "status makes no blob request");
    std::thread::sleep(Duration::from_millis(1500));
    let idle: u64 = counts(&server)
        .iter()
        .zip(&blob_before)
        .map(|(a, b)| a.saturating_sub(*b))
        .sum();
    budget::check(
        "plugins.idle.requests",
        idle,
        "the blob requests of an idle node with a plugin of every tier",
    );
    assert_eq!(
        seen.requests.load(Ordering::SeqCst),
        plugin_before,
        "no request to the gRPC plugin while idle"
    );
    assert_eq!(seen.connections.load(Ordering::SeqCst), 1, "no reconnect");
    drop(node);
}
