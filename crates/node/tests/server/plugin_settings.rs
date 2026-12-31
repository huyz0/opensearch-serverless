//! docs/specs/plugin-settings AC-2, AC-3, AC-4, AC-6: a booted node checks the
//! keys a gRPC plugin declares, tells the plugin its values once at start and
//! again when the register changes them, and not otherwise.

#![cfg(all(
    feature = "reader",
    feature = "writer",
    feature = "coordinator",
    feature = "plugins-grpc"
))]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use oss_ext::lifecycle::Event;
use oss_ext_grpc::wire::{
    DESCRIBE_PATH, encode_call_response, encode_describe_response, frame, parse_call_request,
    unframe,
};
use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;

use crate::support;

const MANIFEST: &str = r#"{"plugin":{"id":"setp","version":"1.0.0","api":"1.0"},
"points":[{"name":"lifecycle","version":1}],
"events":["settings.changed"],
"settings":[
{"key":"plugins.setp.size","type":"int","default":5,"min":1,"max":10,"dynamic":true,"doc":"size"},
{"key":"plugins.setp.fixed","type":"int","default":2,"min":1,"max":10,"doc":"read at start"}]}"#;

/// The `settings.changed` data the plugin process was sent, in order.
#[derive(Default)]
struct Seen {
    data: Mutex<Vec<String>>,
    calls: AtomicUsize,
}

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
                let s = Arc::clone(&s);
                tokio::spawn(async move {
                    let Ok(mut conn) = h2::server::handshake(stream).await else {
                        return;
                    };
                    while let Some(Ok((request, mut respond))) = conn.accept().await {
                        let describe = request.uri().path() == DESCRIBE_PATH;
                        let mut body = request.into_body();
                        let mut got: Vec<u8> = Vec::new();
                        while let Some(Ok(chunk)) = body.data().await {
                            let _ = body.flow_control().release_capacity(chunk.len());
                            got.extend_from_slice(&chunk);
                        }
                        let answer = if describe {
                            encode_describe_response(MANIFEST.as_bytes())
                        } else {
                            s.calls.fetch_add(1, Ordering::SeqCst);
                            if let Ok(msg) = unframe(&got, 1 << 20)
                                && let Ok(call) = parse_call_request(msg, 1 << 20)
                                && let Ok(event) = Event::decode(call.input)
                                && event.kind == "settings.changed"
                            {
                                s.data.lock().expect("seen").push(event.data);
                            }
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

fn boot(root: &std::path::Path, policy: &str) -> Node {
    let root = root.display().to_string();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                "OSS_CLUSTER_SETTINGS_POLL_MS" => "50",
                "OSS_EXTENSIONS_PERCENT" => "20",
                "OSS_PLUGINS" => policy,
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

fn put(node: &Node, body: &str) -> support::Reply {
    support::request(
        node.addr(),
        "PUT",
        "/_cluster/settings",
        Some(body.as_bytes()),
    )
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(20), "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn sent(seen: &Seen) -> Vec<String> {
    seen.data.lock().expect("seen").clone()
}

#[test]
fn a_declared_setting_is_checked_delivered_at_start_and_again_when_it_changes() {
    let dir = TempDir::new("plugin-settings");
    let socket =
        std::env::temp_dir().join(format!("oss-plugin-settings-{}.sock", std::process::id()));
    let seen = plugin(&socket);
    let policy = format!(
        r#"{{"plugins":[{{"id":"setp","tier":"grpc","socket":"{}"}}]}}"#,
        socket.display()
    );
    let node = boot(dir.path(), &policy);
    // AC-3: told its defaults once after it loads.
    wait_for("the initial values", || !sent(&seen).is_empty());
    assert_eq!(
        sent(&seen)[0],
        r#"{"plugins.setp.fixed":"2","plugins.setp.size":"5"}"#
    );
    // AC-2: a value within its bounds is taken, outside them refused.
    let bad = put(&node, r#"{"persistent":{"plugins.setp.size":99}}"#);
    assert_eq!(bad.status, 400, "{}", bad.text());
    assert!(bad.text().contains("plugins.setp.size"), "{}", bad.text());
    let ok = put(&node, r#"{"persistent":{"plugins.setp.size":7}}"#);
    assert_eq!(ok.status, 200, "{}", ok.text());
    assert!(
        ok.header("warning").is_none(),
        "a declared key is not reported as unread"
    );
    // AC-3: the change reaches the plugin; AC-4: over gRPC.
    wait_for("the changed value", || sent(&seen).len() >= 2);
    assert_eq!(
        sent(&seen)[1],
        r#"{"plugins.setp.fixed":"2","plugins.setp.size":"7"}"#
    );
    // A key no plugin declares is stored with the unknown-key warning, as before.
    let other = put(&node, r#"{"persistent":{"plugins.nobody.x":1}}"#);
    assert_eq!(other.status, 200, "{}", other.text());
    assert!(
        other.header("warning").is_some(),
        "unknown key is warned of"
    );
    // No further event while nothing of the plugin's changed.
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(sent(&seen).len(), 2, "{:?}", sent(&seen));
    let _ = seen.calls.load(Ordering::SeqCst);
    drop(node);
}
