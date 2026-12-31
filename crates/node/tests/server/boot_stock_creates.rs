//! docs/specs/unlisted-indices, slice 2: a booted route node, its upstream
//! set by the cluster settings API, creates no index or alias under a name a
//! stand-in stock cluster holds, by explicit create, by a bulk item's
//! auto-create or by an alias, and sends that cluster no write it did not
//! ask to hold.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;
use serde_json::Value;

use crate::support;

/// The stand-in holds every name with this prefix: the question whether it
/// holds a name answers 200 for them, 404 otherwise.
const HELD: &str = "java-";

fn boot(root: &std::path::Path) -> Node {
    let root = root.display().to_string();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

fn call(node: &Node, method: &str, target: &str, body: Option<&str>) -> (u16, Value) {
    let r = support::request(node.addr(), method, target, body.map(str::as_bytes));
    let text = r.text();
    (
        r.status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

/// A stand-in stock node whose plugin list answers `plugins`; every request
/// line it is sent is recorded.
fn stock(plugins: u16) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let origin = format!("http://{}", listener.local_addr().expect("addr"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let Ok(mut socket) = socket else { return };
            let line = request_line(&mut socket);
            let status = match line.split(' ').collect::<Vec<_>>()[..] {
                ["GET", path, _] if is_question(path) => {
                    if path.trim_start_matches('/').starts_with(HELD) {
                        200
                    } else {
                        404
                    }
                }
                // A read the route node diverts, of a name it does not hold.
                ["HEAD", ..] => 404,
                ["GET", path, _] if path.starts_with("/_nodes/_local/plugins") => plugins,
                _ => 201,
            };
            let asked = is_question(&line);
            log.lock().expect("log").push(line);
            let body = if status == 200 && asked {
                r#"{"java-x":{"settings":{},"defaults":{"index.default_pipeline":"_none"}}}"#
            } else {
                "{}"
            };
            let reply = format!(
                "HTTP/1.1 {status} X\r\ncontent-length: {}\r\ncontent-type: application/json\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(reply.as_bytes());
        }
    });
    (origin, seen)
}

/// Whether `path` asks whether the stock cluster holds a name.
fn is_question(path: &str) -> bool {
    path.contains("/_settings/index.default_pipeline")
}

/// The request line, after reading the head and any declared body.
fn request_line(socket: &mut TcpStream) -> String {
    let mut got = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        if let Some(end) = got.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&got[..end]).to_ascii_lowercase();
            let length = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length: "))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if got.len() >= end.saturating_add(4).saturating_add(length) {
                break;
            }
        }
        match socket.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => got.extend_from_slice(&buf[..n]),
        }
    }
    String::from_utf8_lossy(&got)
        .lines()
        .next()
        .unwrap_or("")
        .to_owned()
}

#[test]
fn a_route_node_creates_nothing_under_a_name_the_stock_cluster_holds() {
    let dir = TempDir::new("boot-stock-creates");
    let node = boot(dir.path());
    let (origin, seen) = stock(200);
    let body = format!(r#"{{"persistent":{{"serverless.stock.upstream":"{origin}"}}}}"#);
    let (status, answer) = call(&node, "PUT", "/_cluster/settings", Some(&body));
    assert_eq!(status, 200, "{answer}");

    // The node follows the setting at its next poll.
    let started = Instant::now();
    for probe in 0.. {
        let (status, _) = call(&node, "PUT", &format!("/java-probe-{probe}"), Some("{}"));
        if status != 200 {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "never applied");
        std::thread::sleep(Duration::from_millis(250));
    }
    seen.lock().expect("seen").clear();
    let refused = call(&node, "PUT", "/java-logs", Some("{}"));
    assert_eq!(refused.0, 400, "{}", refused.1);
    assert_eq!(
        refused.1["error"]["type"], "resource_already_exists_exception",
        "{}",
        refused.1
    );

    let bulk = "{\"index\":{\"_index\":\"java-logs\",\"_id\":\"1\"}}\n{\"a\":1}\n\
                {\"index\":{\"_index\":\"new-logs\",\"_id\":\"1\"}}\n{\"a\":1}\n";
    let (status, answer) = call(&node, "POST", "/_bulk?refresh=true", Some(bulk));
    assert_eq!(status, 200, "{answer}");
    let items = answer["items"].as_array().expect("items");
    assert_eq!(items[0]["index"]["status"], 400, "{answer}");
    assert_eq!(items[1]["index"]["status"], 201, "{answer}");

    let (status, answer) = call(
        &node,
        "POST",
        "/_aliases",
        Some(r#"{"actions":[{"add":{"index":"new-logs","alias":"java-alias"}}]}"#),
    );
    assert_eq!(status, 400, "{answer}");
    assert_eq!(
        answer["error"]["type"], "resource_already_exists_exception",
        "{answer}"
    );

    // An alias asked for at create is refused before the index is made.
    let (status, answer) = call(
        &node,
        "PUT",
        "/own-with-alias",
        Some(r#"{"aliases":{"java-alias":{}}}"#),
    );
    assert_eq!(status, 400, "{answer}");
    assert_eq!(
        call(&node, "HEAD", "/own-with-alias", None).0,
        404,
        "nothing made"
    );

    // A data stream Java holds the name of is refused, and its backing
    // index is never made.
    let (status, answer) = call(
        &node,
        "PUT",
        "/_index_template/java-streams",
        Some(r#"{"index_patterns":["java-ds*"],"data_stream":{}}"#),
    );
    assert_eq!(status, 200, "{answer}");
    let (status, answer) = call(&node, "PUT", "/_data_stream/java-ds", None);
    assert_eq!(status, 400, "{answer}");
    assert_eq!(
        answer["error"]["type"], "resource_already_exists_exception",
        "{answer}"
    );

    // A name made here is served here from now on.
    let (status, answer) = call(&node, "GET", "/new-logs/_doc/1", None);
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["_source"]["a"], 1);

    let sent = seen.lock().expect("seen").clone();
    assert!(
        sent.iter().all(|line| is_question(line)
            || line.starts_with("HEAD ")
            || line.starts_with("GET /_nodes/_local/plugins")),
        "only questions reach the stock cluster: {sent:?}"
    );
}

#[test]
fn a_route_node_creates_nothing_beside_a_secured_stock_cluster() {
    let dir = TempDir::new("boot-stock-secured");
    let node = boot(dir.path());
    let (origin, _seen) = stock(401);
    let body = format!(r#"{{"persistent":{{"serverless.stock.upstream":"{origin}"}}}}"#);
    let (status, answer) = call(&node, "PUT", "/_cluster/settings", Some(&body));
    assert_eq!(status, 200, "{answer}");
    let started = Instant::now();
    let refused = loop {
        let (status, answer) = call(
            &node,
            "PUT",
            &format!("/fresh-{}", started.elapsed().as_millis()),
            Some("{}"),
        );
        if status != 200 {
            break answer;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "never applied");
        std::thread::sleep(Duration::from_millis(250));
    };
    let reason = refused["error"]["reason"].as_str().unwrap_or_default();
    assert!(reason.contains("security plugin"), "{refused}");
}
