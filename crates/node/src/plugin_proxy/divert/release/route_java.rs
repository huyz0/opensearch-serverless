//! A scripted stock cluster for the release routes' tests: answers by
//! path, keeping its write block and whether its index was deleted, and
//! records each request line and body.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Java's state of `logs`: one never-published shard, blocked or not.
fn state(blocked: bool, deleted: bool) -> String {
    if deleted {
        return r#"{"metadata":{"indices":{}}}"#.to_owned();
    }
    let block = if blocked {
        r#","blocks":{"indices":{"logs":{"8":{"description":"index write (api)","retryable":false,"levels":["write"]}}}}"#
    } else {
        ""
    };
    format!(
        r#"{{"metadata":{{"indices":{{"logs":{{"mapping_version":1,"settings_version":{},"aliases_version":1,
"routing_num_shards":1,"state":"open",
"settings":{{"index.number_of_shards":"1","index.uuid":"Uu1","index.refresh_interval":"1s",
"index.routing.allocation.require.oss_storage_hybrid":"true"{}}},
"mappings":{{"_doc":{{"properties":{{"a":{{"type":"keyword"}}}}}}}},"aliases":[]}}}}}}{block}}}"#,
        if blocked { 3 } else { 2 },
        if blocked {
            r#","index.blocks.write":"true""#
        } else {
            ""
        }
    )
}

/// The stock cluster: answers by path, keeping its write block, and
/// records each request line and body.
pub(super) struct Java {
    pub(super) origin: String,
    pub(super) seen: Arc<Mutex<Vec<String>>>,
    /// Whether the release's fence is refused.
    pub(super) refuse_fence: Arc<AtomicBool>,
}

pub(super) fn java(primary: &'static str) -> Java {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let origin = format!("http://{}", listener.local_addr().expect("addr"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&seen);
    let blocked = Arc::new(AtomicBool::new(false));
    let deleted = Arc::new(AtomicBool::new(false));
    let refuse_fence = Arc::new(AtomicBool::new(false));
    let refuse = Arc::clone(&refuse_fence);
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { return };
            let mut reader = BufReader::new(conn.try_clone().expect("clone"));
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                continue;
            }
            let mut length = 0;
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).is_err() || header == "\r\n" || header.is_empty() {
                    break;
                }
                let lower = header.to_ascii_lowercase();
                if let Some(n) = lower.strip_prefix("content-length:") {
                    length = n.trim().parse().unwrap_or(0);
                }
                if lower.starts_with("authorization:") {
                    kept.lock().unwrap().push("credentials".to_owned());
                }
            }
            let mut body = vec![0; length];
            let _ = reader.read_exact(&mut body);
            let body = String::from_utf8_lossy(&body).into_owned();
            let path = line.split(' ').nth(1).unwrap_or("").to_owned();
            kept.lock()
                .unwrap()
                .push(format!("{} {body}", line.trim_end()));
            let acked = r#"{"acknowledged":true}"#.to_owned();
            let (status, answer) = if path.starts_with("/_nodes/_local/plugins") {
                (
                    200,
                    r#"{"nodes":{"n":{"plugins":[{"name":"x"}]}}}"#.to_owned(),
                )
            } else if path.starts_with("/_cluster/state/") {
                (
                    200,
                    state(
                        blocked.load(Ordering::SeqCst),
                        deleted.load(Ordering::SeqCst),
                    ),
                )
            } else if path == "/logs/_block/write" {
                blocked.store(true, Ordering::SeqCst);
                (
                    200,
                    r#"{"acknowledged":true,"shards_acknowledged":true,"indices":[{"name":"logs","blocked":true}]}"#
                        .to_owned(),
                )
            } else if path == "/logs/_settings" {
                if body.contains("index.blocks.write") {
                    blocked.store(false, Ordering::SeqCst);
                }
                (200, acked)
            } else if path.starts_with("/_index_template/_simulate_index/logs") {
                (
                    200,
                    r#"{"template":{"settings":{"index":{"blocks":{"write":"true"}}}}}"#.to_owned(),
                )
            } else if path.starts_with("/_index_template/oss-release-logs-") {
                if refuse.load(Ordering::SeqCst) {
                    (400, "{}".to_owned())
                } else {
                    (200, acked)
                }
            } else if path.starts_with("/logs?cluster_manager_timeout")
                && line.starts_with("DELETE")
            {
                deleted.store(true, Ordering::SeqCst);
                (200, acked)
            } else if path.starts_with("/_cat/shards/logs") {
                (200, primary.to_owned())
            } else if path.starts_with("/_snapshot/_status") {
                (200, r#"{"snapshots":[]}"#.to_owned())
            } else {
                (404, "{}".to_owned())
            };
            let reply = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
                answer.len()
            );
            let _ = conn.write_all(reply.as_bytes());
        }
    });
    Java {
        origin,
        seen,
        refuse_fence,
    }
}
