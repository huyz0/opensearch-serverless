use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use oss_rest::{Request, Response, RestError};

use super::super::upstreams::{Known, Upstreams};
use super::{Relay, check_target};

#[test]
fn a_target_with_control_characters_is_refused() {
    assert!(check_target("/a/_search", "q=x%20y").is_ok());
    assert!(check_target("/%3Clogs-%7Bnow%2Fd%7D%3E/_search", "").is_ok());
    assert!(check_target("/a\r\nx: y", "").is_err());
    assert!(check_target("/a", "q=\n").is_err());
}

/// Reads one request head, and its body when it has a `content-length`.
pub(super) fn read_request(socket: &mut TcpStream) -> Vec<u8> {
    let mut got = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        if let Some(end) = got.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&got[..end]).to_ascii_lowercase();
            let length = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length: "))
                .and_then(|v| v.trim().parse::<usize>().ok());
            let chunked = head.contains("transfer-encoding: chunked");
            let have = got.len().saturating_sub(end.saturating_add(4));
            let done = match length {
                Some(n) => have >= n,
                None if chunked => got.ends_with(b"0\r\n\r\n"),
                None => true,
            };
            if done {
                return got;
            }
        }
        let n = socket.read(&mut buf).expect("read");
        if n == 0 {
            return got;
        }
        got.extend_from_slice(&buf[..n]);
    }
}

/// A Java node stand-in: each connection's request is recorded, then
/// `answer` decides what to write back.
fn java(answer: fn(&mut TcpStream)) -> (String, Arc<AtomicUsize>, JoinHandle<Vec<Vec<u8>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    let count = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&count);
    listener.set_nonblocking(false).expect("blocking");
    let handle = std::thread::spawn(move || {
        let mut got = Vec::new();
        // One connection a test, unless a test makes more.
        let (mut socket, _) = listener.accept().expect("accept");
        seen.fetch_add(1, Ordering::SeqCst);
        got.push(read_request(&mut socket));
        answer(&mut socket);
        got
    });
    (base, count, handle)
}

fn ok(socket: &mut TcpStream) {
    let body = r#"{"ok":true}"#;
    let answer = format!(
        "HTTP/1.1 201 Created\r\ncontent-type: application/json\r\nx-opensearch-version: OpenSearch/3.10.0\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(answer.as_bytes()).expect("write");
}

fn hang_up(_: &mut TcpStream) {}

fn slow(socket: &mut TcpStream) {
    std::thread::sleep(Duration::from_millis(1500));
    ok(socket);
}

pub(super) fn known(bases: Vec<String>, max_body: u64) -> Known {
    Known {
        bases,
        max_body,
        security: false,
        checked: true,
        ..Known::default()
    }
}

fn serve(relay: Relay) -> oss_rest::Server {
    serve_with(relay, |relay, req, resp| {
        super::Forward::forward(relay, req, resp)
    })
}

pub(super) type Handle = fn(&Relay, &mut Request<'_>, &mut Response<'_>) -> Result<(), RestError>;

pub(super) fn serve_with(relay: Relay, handle: Handle) -> oss_rest::Server {
    let relay = Arc::new(relay);
    let router = oss_rest::Router::new().with_fallback(
        move |req: &mut Request<'_>, resp: &mut Response<'_>| -> Result<(), RestError> {
            handle(relay.as_ref(), req, resp)
        },
    );
    let budget = oss_mem::MemoryBudget::new(
        &oss_mem::BudgetConfig::new(16 << 20)
            .with_pool(oss_mem::Pool::RequestBodies, 16 << 20)
            .expect("bodies"),
    );
    let config = oss_rest::ServerConfig {
        workers: 2,
        max_connections: 4,
        body_buffers: 4,
        ..oss_rest::ServerConfig::default()
    };
    oss_rest::Server::start(
        TcpListener::bind("127.0.0.1:0").expect("listener"),
        config,
        router,
        &budget,
    )
    .expect("server")
}

/// Sends `raw` as written and reads the status line and body.
pub(super) fn raw(server: &oss_rest::Server, raw: &[u8]) -> (u16, String) {
    let mut socket = TcpStream::connect(server.local_addr()).expect("connect");
    socket
        .set_read_timeout(Some(Duration::from_secs(30)))
        .expect("timeout");
    socket.write_all(raw).expect("write");
    let mut got = Vec::new();
    let mut buf = [0u8; 4096];
    // The answer closes the connection; a bounded read until then.
    while got.len() < 1 << 20 {
        match socket.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => got.extend_from_slice(&buf[..n]),
        }
    }
    let text = String::from_utf8_lossy(&got).into_owned();
    let status = text
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_owned())
        .unwrap_or_default();
    (status, body)
}

#[test]
fn a_request_goes_to_a_java_node_and_its_answer_comes_back() {
    let (base, _, java) = java(ok);
    let upstreams = Arc::new(Upstreams::default());
    let server = serve(Relay::new(Arc::clone(&upstreams), 1));
    let (status, body) = raw(
        &server,
        b"GET /rig-a/_search?q=x HTTP/1.1\r\nconnection: close\r\n\r\n",
    );
    assert_eq!(status, 503);
    assert!(
        body.contains("stock_forward_unavailable_exception"),
        "{body}"
    );
    // A node refusing connections is passed over.
    upstreams.set(known(vec!["http://127.0.0.1:1".to_owned(), base], 1 << 20));
    upstreams.turn();
    upstreams.turn();
    let (status, body) = raw(
        &server,
        b"GET /rig-a/_search?q=x HTTP/1.1\r\nx-forwarded-for: 10.0.0.9\r\nforwarded: for=10.0.0.9\r\nx-proxy-user: admin\r\nproxy-authorization: x\r\nconnection: close, x-drop\r\nx-drop: 1\r\nx-keep: 2\r\n\r\n",
    );
    assert_eq!((status, body.as_str()), (201, r#"{"ok":true}"#));
    let sent = String::from_utf8(java.join().expect("java").remove(0)).expect("utf8");
    assert!(
        sent.starts_with("GET /rig-a/_search?q=x HTTP/1.1\r\n"),
        "{sent}"
    );
    let lower = sent.to_ascii_lowercase();
    for gone in ["10.0.0.9", "x-proxy-user", "proxy-authorization", "x-drop"] {
        assert!(!lower.contains(gone), "{gone} in {sent}");
    }
    assert!(lower.contains("x-keep: 2"), "{sent}");
}

#[test]
fn a_target_that_is_not_a_path_never_reaches_another_host() {
    let (base, count, _java) = java(ok);
    let upstreams = Arc::new(Upstreams::default());
    upstreams.set(known(vec![base], 1 << 20));
    let server = serve(Relay::new(upstreams, 1));
    for target in ["@127.0.0.1:1/latest/meta-data", "127.0.0.1:1/x"] {
        let (status, body) = raw(
            &server,
            format!("GET {target} HTTP/1.1\r\nconnection: close\r\n\r\n").as_bytes(),
        );
        assert!((400..500).contains(&status), "{target}: {status} {body}");
    }
    assert_eq!(count.load(Ordering::SeqCst), 0, "nothing reached the node");
}

#[test]
fn a_post_whose_body_was_sent_is_not_replayed() {
    let (base, count, first) = java(hang_up);
    let upstreams = Arc::new(Upstreams::default());
    // The node that hangs up first, then one that would answer.
    let (spare, spare_count, _spare) = java(ok);
    upstreams.set(known(vec![base, spare], 1 << 20));
    upstreams.turn();
    upstreams.turn();
    let server = serve(Relay::new(upstreams, 1));
    let (status, body) = raw(
        &server,
        b"POST /i/_doc HTTP/1.1\r\ncontent-type: application/json\r\ncontent-length: 7\r\nconnection: close\r\n\r\n{\"a\":1}",
    );
    assert_eq!(status, 502, "{body}");
    assert!(body.contains("stock_forward_failed_exception"), "{body}");
    assert!(first.join().expect("java")[0].ends_with(b"{\"a\":1}"));
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert_eq!(spare_count.load(Ordering::SeqCst), 0, "not replayed");
}

#[test]
fn a_body_over_the_java_bound_and_a_slow_answer_are_named() {
    let upstreams = Arc::new(Upstreams::default());
    let (base, _, _java) = java(slow);
    upstreams.set(known(vec![base], 4));
    let server = serve(Relay::waiting(
        Arc::clone(&upstreams),
        1,
        Duration::from_millis(300),
    ));
    let (status, _) = raw(
        &server,
        b"POST /i/_doc HTTP/1.1\r\ncontent-type: application/json\r\ncontent-length: 7\r\nconnection: close\r\n\r\n{\"a\":1}",
    );
    assert_eq!(status, 413);
    let (status, body) = raw(&server, b"GET /slow HTTP/1.1\r\nconnection: close\r\n\r\n");
    assert_eq!(status, 504, "{body}");
    assert!(body.contains("stock_forward_timeout_exception"), "{body}");
}

#[test]
fn a_gzip_body_goes_on_as_read() {
    use flate2::Compression;
    use flate2::write::GzEncoder;
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    gz.write_all(b"{\"index\":{}}\n{\"a\":1}\n").expect("gzip");
    let packed = gz.finish().expect("gzip");
    let (base, _, java) = java(ok);
    let upstreams = Arc::new(Upstreams::default());
    upstreams.set(known(vec![base], 1 << 20));
    let server = serve(Relay::new(upstreams, 1));
    let mut request = format!(
        "POST /_bulk HTTP/1.1\r\ncontent-type: application/x-ndjson\r\ncontent-encoding: gzip\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        packed.len()
    )
    .into_bytes();
    request.extend_from_slice(&packed);
    assert_eq!(raw(&server, &request).0, 201);
    let sent = String::from_utf8(java.join().expect("java").remove(0)).expect("utf8");
    assert!(
        !sent.to_ascii_lowercase().contains("content-encoding"),
        "{sent}"
    );
    assert!(sent.contains("{\"index\":{}}\n{\"a\":1}\n"), "{sent}");
}

#[test]
fn with_no_java_node_serving_http_the_answer_is_named() {
    let upstreams = Arc::new(Upstreams::default());
    upstreams.set(Known::default());
    let server = serve(Relay::new(upstreams, 1));
    let (status, body) = raw(&server, b"GET /x HTTP/1.1\r\nconnection: close\r\n\r\n");
    assert_eq!(status, 503);
    assert!(
        body.contains("no Java node of the cluster serves HTTP"),
        "{body}"
    );
}

/// Reads the whole body, as a create does before it forwards.
pub(super) fn drained(req: &mut Request<'_>) -> Result<Vec<u8>, RestError> {
    let mut body = Vec::new();
    while let Some(chunk) = req.body().next_chunk()? {
        body.extend_from_slice(chunk);
    }
    Ok(body)
}

static MADE: AtomicUsize = AtomicUsize::new(0);

#[test]
fn a_made_body_is_made_only_once_a_node_can_take_it_and_sent_whole() {
    fn made(
        relay: &Relay,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let sent = drained(req)?;
        let most = sent.len().saturating_add(5);
        let make = Box::new(move || {
            MADE.fetch_add(1, Ordering::SeqCst);
            Ok([sent.as_slice(), b"-made"].concat())
        });
        super::Forward::forward_made(relay, req, resp, most, make)
    }
    // No node known: the body is never made.
    let server = serve_with(Relay::new(Arc::new(Upstreams::default()), 1), made);
    let request =
        b"PUT /x HTTP/1.1\r\nhost: a\r\ncontent-length: 4\r\nconnection: close\r\n\r\nbody";
    assert_eq!(raw(&server, request).0, 503);
    assert_eq!(MADE.load(Ordering::SeqCst), 0);

    // A body that could be over the Java nodes' bound: never made.
    let upstreams = Arc::new(Upstreams::default());
    upstreams.set(known(vec!["http://127.0.0.1:1".to_owned()], 8));
    let server = serve_with(Relay::new(upstreams, 1), made);
    assert_eq!(raw(&server, request).0, 413);
    assert_eq!(MADE.load(Ordering::SeqCst), 0);

    let (base, count, handle) = java(ok);
    let upstreams = Arc::new(Upstreams::default());
    upstreams.set(known(vec![base], 100 << 20));
    let server = serve_with(Relay::new(upstreams, 1), made);
    assert_eq!(raw(&server, request).0, 201);
    assert_eq!(MADE.load(Ordering::SeqCst), 1);
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let got = handle.join().expect("java").remove(0);
    let text = String::from_utf8_lossy(&got).to_ascii_lowercase();
    assert!(text.ends_with("\r\n\r\nbody-made"), "{text}");
    assert_eq!(text.matches("content-length: 9").count(), 1, "{text}");
    assert!(!text.contains("transfer-encoding"), "{text}");
}

#[test]
fn bytes_read_first_go_first_and_a_refusing_node_is_passed_over() {
    fn after(
        relay: &Relay,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let read = drained(req)?;
        super::Forward::forward_after(relay, req, resp, read)
    }
    let (base, count, handle) = java(ok);
    let refusing = TcpListener::bind("127.0.0.1:0").expect("bind");
    let closed = format!("http://{}", refusing.local_addr().expect("addr"));
    drop(refusing);
    let upstreams = Arc::new(Upstreams::default());
    upstreams.set(known(vec![closed.clone(), base.clone()], 100 << 20));
    let server = serve_with(Relay::new(upstreams, 1), after);
    let request = b"PUT /x HTTP/1.1\r\nhost: a\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
    assert_eq!(raw(&server, request).0, 201);
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let got = handle.join().expect("java").remove(0);
    let text = String::from_utf8_lossy(&got);
    assert!(text.contains("hello world"), "{text}");
}

#[test]
fn bytes_read_first_go_first_and_the_rest_follows_as_it_streams() {
    fn first_chunk(
        relay: &Relay,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let read = req
            .body()
            .next_chunk()?
            .map(<[u8]>::to_vec)
            .unwrap_or_default();
        assert!(!read.is_empty());
        super::Forward::forward_after(relay, req, resp, read)
    }
    let (base, _, handle) = java(ok);
    let upstreams = Arc::new(Upstreams::default());
    upstreams.set(known(vec![base], 100 << 20));
    let server = serve_with(Relay::new(upstreams, 1), first_chunk);
    let body: Vec<u8> = (0..300_000u32)
        .map(|i| b'a' + u8::try_from(i % 26).unwrap_or(0))
        .collect();
    let mut request = format!(
        "PUT /x HTTP/1.1\r\nhost: a\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    request.extend_from_slice(&body);
    assert_eq!(raw(&server, &request).0, 201);
    let got = handle.join().expect("java").remove(0);
    let end = got.windows(4).position(|w| w == b"\r\n\r\n").expect("head");
    let head = String::from_utf8_lossy(&got[..end]).to_ascii_lowercase();
    // The whole length is not known once part is read: it goes chunked.
    assert!(head.contains("transfer-encoding: chunked"), "{head}");
    assert_eq!(dechunk(&got[end.saturating_add(4)..]), body);
}

fn dechunk(mut rest: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let line = rest
            .windows(2)
            .position(|w| w == b"\r\n")
            .expect("size line");
        let size = usize::from_str_radix(std::str::from_utf8(&rest[..line]).expect("size"), 16)
            .expect("hex");
        if size == 0 {
            return out;
        }
        let start = line.saturating_add(2);
        let stop = start.saturating_add(size);
        out.extend_from_slice(&rest[start..stop]);
        rest = &rest[stop.saturating_add(2)..];
    }
}
