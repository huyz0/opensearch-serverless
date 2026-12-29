//! A bulk forwarded on a path index Java holds, through a real server: its
//! action lines are checked as they stream, and a refused one reaches Java
//! only as a body cut short on a dropped connection.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::super::tests::{node, set_upstream, set_upstream_with};

/// What a stand-in stock node saw of one request: its bytes, and whether
/// they made a whole request before the connection ended.
#[derive(Debug, Clone)]
struct Seen {
    bytes: Vec<u8>,
    whole: bool,
}

/// Where a request read so far ends, if it is whole.
fn whole(got: &[u8]) -> Option<usize> {
    let end = got
        .windows(4)
        .position(|w| w == b"\r\n\r\n")?
        .saturating_add(4);
    let head = String::from_utf8_lossy(&got[..end]).to_ascii_lowercase();
    if head.contains("transfer-encoding: chunked") {
        let body = &got[end..];
        return body
            .windows(5)
            .position(|w| w == b"0\r\n\r\n")
            .filter(|at| *at == 0 || body[..*at].ends_with(b"\r\n"))
            .map(|at| end.saturating_add(at).saturating_add(5));
    }
    let length = head
        .lines()
        .find_map(|l| l.strip_prefix("content-length: "))
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(0);
    (got.len() >= end.saturating_add(length)).then(|| end.saturating_add(length))
}

/// A stock stand-in that holds `java-logs` and answers a whole request
/// `200`, recording each connection's bytes.
fn stock() -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let origin = format!("http://{}", listener.local_addr().expect("addr"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let Ok(mut socket) = socket else { return };
            socket
                .set_read_timeout(Some(Duration::from_secs(20)))
                .expect("timeout");
            let mut got = Vec::new();
            let mut buf = [0u8; 4096];
            let done = loop {
                if let Some(end) = whole(&got) {
                    break Some(end);
                }
                match socket.read(&mut buf) {
                    Ok(0) | Err(_) => break None,
                    Ok(n) => got.extend_from_slice(&buf[..n]),
                }
            };
            let head = String::from_utf8_lossy(&got).into_owned();
            log.lock().expect("log").push(Seen {
                bytes: got,
                whole: done.is_some(),
            });
            if done.is_none() {
                continue;
            }
            let asked = is_question(head.as_bytes());
            let status = if asked && !head.starts_with("GET /java-logs/") {
                404
            } else {
                200
            };
            let body = match (asked, status) {
                (true, 200) => {
                    r#"{"java-logs":{"settings":{},"defaults":{"index.default_pipeline":"_none"}}}"#
                }
                (true, _) => "",
                _ => r#"{"errors":false}"#,
            };
            let reply = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(reply.as_bytes());
        }
    });
    (origin, seen)
}

/// Whether a request the stand-in got asks whether it holds a name.
fn is_question(request: &[u8]) -> bool {
    request.starts_with(b"GET ")
        && request
            .windows(b"/_settings/index.default_pipeline".len())
            .any(|w| w == b"/_settings/index.default_pipeline")
}

/// Sends `raw` on one connection and reads until the node closes it.
fn exchange(addr: std::net::SocketAddr, raw: &[u8]) -> String {
    let mut socket = TcpStream::connect(addr).expect("connect");
    socket
        .set_read_timeout(Some(Duration::from_secs(30)))
        .expect("timeout");
    socket.write_all(raw).expect("write");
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

/// A bulk request on `path`, its body framed by length.
fn bulk(path: &str, content_type: &str, body: &str, close: bool) -> String {
    let close = if close { "Connection: close\r\n" } else { "" };
    format!(
        "POST {path} HTTP/1.1\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{close}\r\n{body}",
        body.len()
    )
}

/// A bulk whose second item names another index.
const BAD: &str = "{\"index\":{}}\n{\"a\":1}\n{\"index\":{\"_index\":\"other\"}}\n{\"a\":2}\n";
/// A request this node serves itself after a refused bulk: a write to a
/// name neither home holds has no route here and is answered here.
const AFTER: &str = "GET /_nothing_here HTTP/1.1\r\nConnection: close\r\n\r\n";

/// The requests other than questions a stand-in recorded, waiting up to
/// a few seconds for `n` of them: the stand-in records a dropped
/// connection after the client has its answer.
fn forwarded(seen: &Mutex<Vec<Seen>>, n: usize) -> Vec<Seen> {
    let deadline = std::time::Instant::now()
        .checked_add(Duration::from_secs(10))
        .expect("deadline");
    loop {
        let sent: Vec<Seen> = seen
            .lock()
            .expect("seen")
            .iter()
            .filter(|s| !is_question(&s.bytes))
            .cloned()
            .collect();
        if sent.len() >= n || std::time::Instant::now() > deadline {
            return sent;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_bulk_naming_only_its_path_index_reaches_java_whole() {
    let node = node();
    let (origin, seen) = stock();
    set_upstream(&node, &origin);
    let body = "{\"index\":{\"_id\":\"1\"}}\n{\"a\":1}\n{\"delete\":{\"_id\":\"2\"}}\n";
    let answer = exchange(
        node.server.local_addr(),
        bulk("/java-logs/_bulk", "application/x-ndjson", body, true).as_bytes(),
    );
    assert!(answer.contains(r#""errors":false"#), "{answer}");
    let sent = forwarded(&seen, 1);
    assert_eq!(sent.len(), 1);
    assert!(sent[0].whole);
    assert!(sent[0].bytes.ends_with(body.as_bytes()));
}

#[test]
fn a_refused_bulk_reaches_java_cut_short_and_the_client_gets_a_400_on_a_live_connection() {
    let node = node();
    let (origin, seen) = stock();
    set_upstream(&node, &origin);
    let mut raw = bulk("/java-logs/_bulk", "application/json", BAD, false).into_bytes();
    raw.extend_from_slice(AFTER.as_bytes());
    let answer = exchange(node.server.local_addr(), &raw);
    assert!(answer.starts_with("HTTP/1.1 400"), "{answer}");
    assert!(answer.contains("[other]"), "{answer}");
    assert_eq!(
        answer.matches("HTTP/1.1 ").count(),
        2,
        "the body was read to its end and the next request answered: {answer}"
    );
    let sent = forwarded(&seen, 1);
    assert_eq!(sent.len(), 1);
    assert!(
        !sent[0].whole,
        "the connection was dropped before the body ended"
    );
    let text = String::from_utf8_lossy(&sent[0].bytes);
    assert!(!text.contains("other"), "{text}");
}

#[test]
fn a_refused_chunked_bulk_never_gets_its_terminator() {
    let node = node();
    let (origin, seen) = stock();
    set_upstream(&node, &origin);
    let mut raw = String::from(
        "POST /java-logs/_bulk HTTP/1.1\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
    );
    for part in BAD.as_bytes().chunks(9) {
        raw.push_str(&format!(
            "{:x}\r\n{}\r\n",
            part.len(),
            String::from_utf8_lossy(part)
        ));
    }
    raw.push_str("0\r\n\r\n");
    let answer = exchange(node.server.local_addr(), raw.as_bytes());
    assert!(answer.starts_with("HTTP/1.1 400"), "{answer}");
    let sent = forwarded(&seen, 1);
    assert_eq!(sent.len(), 1);
    assert!(!sent[0].whole, "no chunked terminator reached the stand-in");
    let text = String::from_utf8_lossy(&sent[0].bytes);
    assert!(
        text.to_ascii_lowercase()
            .contains("transfer-encoding: chunked"),
        "{text}"
    );
    assert!(!text.contains("other"), "{text}");
}

#[test]
fn a_bulk_java_could_send_elsewhere_is_refused_before_its_body_is_sent() {
    let node = node();
    let (origin, seen) = stock();
    set_upstream(&node, &origin);
    let good = "{\"index\":{}}\n{\"a\":1}\n";
    for (path, content_type, status) in [
        ("/java-logs/_bulk?pipeline=p", "application/json", 400),
        ("/java-logs/_bulk?pipe%6Cine=p", "application/json", 400),
        ("/java-logs/_bulk?a=b;pipeline=p", "application/json", 400),
        ("/java-logs/_bulk", "application/smile", 406),
        ("/java-logs/_bulk", "text/plain", 406),
    ] {
        let answer = exchange(
            node.server.local_addr(),
            bulk(path, content_type, good, true).as_bytes(),
        );
        assert!(
            answer.starts_with(&format!("HTTP/1.1 {status}")),
            "{path} {content_type}: {answer}"
        );
    }
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        forwarded(&seen, 0).is_empty(),
        "nothing but questions was sent"
    );
}

#[test]
fn a_streaming_bulk_is_never_sent_to_java() {
    let node = node();
    let (origin, seen) = stock();
    set_upstream(&node, &origin);
    let answer = exchange(
        node.server.local_addr(),
        bulk("/java-logs/_bulk/stream", "application/json", BAD, true).as_bytes(),
    );
    assert!(answer.starts_with("HTTP/1.1 4"), "{answer}");
    assert!(seen.lock().expect("seen").is_empty(), "not even a question");
}

#[test]
fn a_document_write_naming_a_pipeline_is_refused_before_it_is_sent() {
    let node = node();
    let (origin, seen) = stock();
    set_upstream(&node, &origin);
    for path in [
        "/java-logs/_doc/1?pipeline=p",
        "/java-logs/_doc?pipeline=p",
        "/java-logs/_create/1?pipeline=p",
    ] {
        let method = if path.contains("_doc?") {
            "POST"
        } else {
            "PUT"
        };
        let raw = format!(
            "{method} {path} HTTP/1.1\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        );
        let answer = exchange(node.server.local_addr(), raw.as_bytes());
        assert!(answer.starts_with("HTTP/1.1 400"), "{path}: {answer}");
        assert!(answer.contains("pipeline"), "{path}: {answer}");
    }
    let answer = exchange(
        node.server.local_addr(),
        b"PUT /java-logs/_doc/1 HTTP/1.1\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
    );
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert_eq!(forwarded(&seen, 1).len(), 1, "only the write without one");
}

#[test]
fn a_refused_bulk_with_a_long_tail_is_read_to_its_end_and_the_next_request_answered() {
    let node = node();
    let (origin, seen) = stock();
    set_upstream(&node, &origin);
    // More after the refused line than the server's own drain would read.
    let tail = format!("{{\"a\":\"{}\"}}\n", "x".repeat(256 << 10));
    let body = format!("{BAD}{{\"index\":{{}}}}\n{tail}");
    let mut raw = bulk("/java-logs/_bulk", "application/json", &body, false).into_bytes();
    raw.extend_from_slice(AFTER.as_bytes());
    let answer = exchange(node.server.local_addr(), &raw);
    assert!(answer.starts_with("HTTP/1.1 400"), "{answer}");
    assert_eq!(answer.matches("HTTP/1.1 ").count(), 2, "{answer}");
    assert!(!forwarded(&seen, 1)[0].whole);
}

#[test]
fn a_gzip_bulk_is_scanned_as_java_would_read_it() {
    use std::io::Write as _;
    let node = node();
    let (origin, seen) = stock();
    set_upstream(&node, &origin);
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(BAD.as_bytes()).expect("gzip");
    let zipped = gz.finish().expect("gzip");
    let mut raw = format!(
        "POST /java-logs/_bulk HTTP/1.1\r\nContent-Type: application/json\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        zipped.len()
    )
    .into_bytes();
    raw.extend_from_slice(&zipped);
    let answer = exchange(node.server.local_addr(), &raw);
    assert!(answer.starts_with("HTTP/1.1 400"), "{answer}");
    assert!(answer.contains("[other]"), "{answer}");
    let sent = forwarded(&seen, 1);
    assert!(!sent[0].whole);
    let text = String::from_utf8_lossy(&sent[0].bytes);
    assert!(
        !text.to_ascii_lowercase().contains("content-encoding"),
        "{text}"
    );
    assert!(!text.contains("other"), "{text}");
}

/// Sends `head` and the first `first` bytes of `body`, waits `pause`, then
/// the rest, and reads until the node closes the connection.
fn exchange_slowly(
    addr: std::net::SocketAddr,
    head: &str,
    (body, first): (&str, usize),
    pause: Duration,
) -> String {
    let mut socket = TcpStream::connect(addr).expect("connect");
    socket
        .set_read_timeout(Some(Duration::from_secs(30)))
        .expect("timeout");
    socket.write_all(head.as_bytes()).expect("head");
    socket.write_all(&body.as_bytes()[..first]).expect("first");
    socket.flush().expect("flush");
    std::thread::sleep(pause);
    // The node may already have answered and closed.
    let _ = socket.write_all(&body.as_bytes()[first..]);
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

/// The setting the deadline tests run under, and a pause well past it.
const DEADLINE: &str = "2";
const LATE: Duration = Duration::from_secs(3);

#[test]
fn a_forwarded_write_whose_body_ends_past_its_deadline_never_reaches_java_whole() {
    let node = node();
    let (origin, seen) = stock();
    set_upstream_with(
        &node,
        &origin,
        &[("serverless.stock.forward_write_seconds", DEADLINE)],
    );
    let body = "{\"index\":{\"_id\":\"1\"}}\n{\"a\":1}\n{\"index\":{\"_id\":\"2\"}}\n{\"a\":2}\n";
    let head = bulk("/java-logs/_bulk", "application/x-ndjson", "", true);
    let head = head.replace(
        "Content-Length: 0",
        &format!("Content-Length: {}", body.len()),
    );
    let answer = exchange_slowly(node.server.local_addr(), &head, (body, 32), LATE);
    assert!(answer.starts_with("HTTP/1.1 504"), "{answer}");
    assert!(answer.contains("forward_write_seconds"), "{answer}");
    let sent = forwarded(&seen, 1);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(!sent[0].whole, "the bulk never ended at Java: {sent:?}");
    let text = String::from_utf8_lossy(&sent[0].bytes);
    assert!(
        text.contains("{\"index\":{\"_id\":\"1\"}}"),
        "it was cut short, not unsent: {text}"
    );
    // A document write is held to the same deadline.
    let doc = "{\"a\":1}";
    let head = format!(
        "PUT /java-logs/_doc/1 HTTP/1.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        doc.len()
    );
    let answer = exchange_slowly(node.server.local_addr(), &head, (doc, 3), LATE);
    assert!(answer.starts_with("HTTP/1.1 504"), "{answer}");
    let sent = forwarded(&seen, 2);
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(!sent[1].whole, "{sent:?}");
    // Within the deadline the same write reaches Java whole.
    let answer = exchange_slowly(
        node.server.local_addr(),
        &head,
        (doc, 3),
        Duration::from_millis(100),
    );
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    let sent = forwarded(&seen, 3);
    assert_eq!(sent.len(), 3, "{sent:?}");
    assert!(sent[2].whole, "{sent:?}");
}

#[test]
fn a_chunked_write_whose_terminator_comes_past_its_deadline_never_gets_it_to_java() {
    let node = node();
    let (origin, seen) = stock();
    set_upstream_with(
        &node,
        &origin,
        &[("serverless.stock.forward_write_seconds", DEADLINE)],
    );
    let head = "PUT /java-logs/_doc/1 HTTP/1.1\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
    let body = "7\r\n{\"a\":1}\r\n0\r\n\r\n";
    // Every byte of the document arrives in time; only the end is late.
    let answer = exchange_slowly(node.server.local_addr(), head, (body, 12), LATE);
    assert!(answer.starts_with("HTTP/1.1 504"), "{answer}");
    let sent = forwarded(&seen, 1);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(!sent[0].whole, "no terminator reached Java: {sent:?}");
}
