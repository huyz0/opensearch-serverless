//! A gRPC plugin named by the policy (docs/specs/plugin-system slice 6):
//! described once at start over its Unix socket, served calls, and shown in
//! the status route as ready, or as refused with the reason when it cannot be
//! reached.

#![cfg(feature = "plugins-grpc")]

use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;

use bytes::Bytes;
use oss_ext_grpc::wire::{
    CALL_PATH, DESCRIBE_PATH, encode_call_response, encode_describe_response, frame,
    parse_call_request,
};
use oss_mem::MemoryBudget;
use oss_node::lifecycle_bus::Bus;
use oss_node::plugins::{Policy, install, load_grpc};
use oss_rest::{Router, Server};
use tokio::net::UnixListener;

use crate::support;

const MANIFEST: &[u8] = br#"{"plugin":{"id":"grpcecho","version":"1.0.0","api":"1.0"},"points":[{"name":"rest","version":1}]}"#;

fn socket(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("oss-node-grpc-{tag}-{}.sock", std::process::id()))
}

/// A plugin process: answers `Describe` with its manifest and `Call` with the input.
fn serve(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
    let path = path.to_owned();
    let (up_tx, up_rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async move {
            let listener = UnixListener::bind(&path).expect("bind");
            up_tx.send(()).expect("up");
            loop {
                let (stream, _) = listener.accept().await.expect("accept");
                tokio::spawn(async move {
                    let mut conn = h2::server::handshake(stream).await.expect("h2");
                    while let Some(Ok((request, mut respond))) = conn.accept().await {
                        tokio::spawn(async move {
                            let path = request.uri().path().to_owned();
                            let mut body = request.into_body();
                            let mut got = Vec::new();
                            while let Some(Ok(chunk)) = body.data().await {
                                let _ = body.flow_control().release_capacity(chunk.len());
                                got.extend_from_slice(&chunk);
                            }
                            let answer = if path == DESCRIBE_PATH {
                                encode_describe_response(MANIFEST)
                            } else {
                                assert_eq!(path, CALL_PATH);
                                let r = parse_call_request(&got[5..], usize::MAX).expect("request");
                                encode_call_response(0, r.input, b"")
                            };
                            let response = http::Response::builder()
                                .status(200)
                                .header("content-type", "application/grpc")
                                .body(())
                                .expect("response");
                            let mut send = respond.send_response(response, false).expect("send");
                            send.send_data(Bytes::from(frame(&answer)), false)
                                .expect("data");
                            let mut trailers = http::HeaderMap::new();
                            trailers.insert("grpc-status", "0".parse().expect("value"));
                            send.send_trailers(trailers).expect("trailers");
                        });
                    }
                });
            }
        });
    });
    up_rx.recv().expect("server up");
}

fn policy(path: &std::path::Path, extra: &str) -> String {
    format!(
        r#"{{"plugins":[{{"id":"grpcecho","tier":"grpc","socket":"{}"{extra}}}]}}"#,
        path.display()
    )
}

/// The status route's answer after the node loads `policy_text`'s gRPC plugins.
fn status(policy_text: &str) -> (serde_json::Value, Server) {
    let loaded = load_grpc(&Policy::parse(policy_text).expect("policy"));
    let backend: Arc<dyn oss_ext::host::Backend> = Arc::new(oss_ext::host::NoBackend);
    let router = install(
        Router::new(),
        policy_text,
        &loaded,
        &backend,
        || 0,
        &Bus::default(),
    )
    .expect("installs");
    let budget = MemoryBudget::new(&support::budget_config());
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    let r = support::request(
        server.local_addr(),
        "GET",
        "/_plugins/_serverless/plugins",
        None,
    );
    (serde_json::from_str(&r.text()).expect("json"), server)
}

// docs/specs/plugin-system slice 6: a plugin on a socket is described at start, ready, and answers calls.
#[test]
fn a_plugin_on_a_socket_is_described_at_start_and_serves_calls() {
    let path = socket("ok");
    serve(&path);
    let text = policy(&path, r#","deadline_ms":2000"#);
    let loaded = load_grpc(&Policy::parse(&text).expect("policy"));
    let plugin = loaded.get("grpcecho").expect("registered");
    assert_eq!(plugin.call("rest", b"hi", 64).expect("call"), b"hi");
    let (v, server) = status(&text);
    server.shutdown();
    assert_eq!(v["plugins"][0]["state"], "ready", "{v}");
    assert_eq!(v["plugins"][0]["tier"], "grpc", "{v}");
}

// docs/specs/plugin-system slice 6: a plugin that cannot be reached, or names no socket, is refused alone and says why.
#[test]
fn a_plugin_that_cannot_be_reached_is_refused_alone_and_says_why() {
    let reason = |text: String| {
        let (v, server) = status(&text);
        server.shutdown();
        assert_eq!(v["plugins"][0]["state"], "refused", "{v}");
        v["plugins"][0]["reason"]
            .as_str()
            .expect("reason")
            .to_owned()
    };
    let absent = policy(&socket("absent"), r#","deadline_ms":500"#);
    assert!(reason(absent).contains("could not be reached on its socket"));
    let bare = r#"{"plugins":[{"id":"grpcecho","tier":"grpc"}]}"#.to_owned();
    assert!(reason(bare).contains("names no socket"));
}
