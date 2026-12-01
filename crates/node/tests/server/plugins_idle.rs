//! docs/specs/plugin-system AC-12, AC-19: a booted node whose policy names a
//! gRPC plugin makes one `Describe` call at start and then, idle, neither a
//! blob request nor a request to the plugin, counted by the meter of an
//! in-process S3 emulator and by the plugin's own counter.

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
                "OSS_EXTENSIONS_PERCENT" => "5",
                "OSS_PLUGINS" => policy,
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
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
    assert_eq!(body["plugins"][0]["state"], "ready", "{body}");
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
