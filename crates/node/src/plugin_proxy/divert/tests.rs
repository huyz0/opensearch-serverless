//! A route node's divert through a real server: reads of names its catalog
//! does not hold, and writes to such a name a stand-in stock node holds,
//! reach that node as sent; everything else is served here, and nothing is
//! sent while no upstream is set.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use oss_blob::{BlobStore, Emulator};
use oss_format::IndexRecord;
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_meta::{ChangeStripes, DeleteMode, DescriptorStore};
use oss_rest::{JSON, Method, Request, Response, RestError, Router, Server, ServerConfig};

use super::{Upstream, mount, parse_origin};

/// The settings a test sets, as a source.
struct Held(BTreeMap<&'static str, String>);

impl oss_types::settings::Source for Held {
    fn value(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }
}

fn local(_: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
    resp.send(200, JSON, br#"{"served":"here"}"#)
}

/// A stock node stand-in: records one request, answers 207 with a body.
fn stock() -> (String, JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let origin = format!("http://{}", listener.local_addr().expect("addr"));
    let handle = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().expect("accept");
        let got = read_request(&mut socket);
        let body = r#"{"served":"stock"}"#;
        let answer = format!(
            "HTTP/1.1 207 Multi-Status\r\ncontent-type: application/json\r\nx-stock: 1\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(answer.as_bytes()).expect("write");
        String::from_utf8_lossy(&got).into_owned()
    });
    (origin, handle)
}

fn read_request(socket: &mut TcpStream) -> Vec<u8> {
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

pub(super) struct Node {
    store: Arc<dyn BlobStore>,
    pub(super) server: Server,
    upstream: Arc<Upstream>,
    descriptors: DescriptorStore,
    _budget: MemoryBudget,
}

pub(super) fn node() -> Node {
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 24, 3));
    let descriptors = || DescriptorStore::new(Arc::clone(&store), "", DeleteMode::Tombstone);
    let stripes = ChangeStripes::new(Arc::clone(&store), "").expect("stripes");
    let upstream = Arc::new(Upstream::default());
    let router = Router::new()
        .route(Method::Get, "/{index}/_search", &[], local)
        .and_then(|r| r.route(Method::Put, "/{index}/_doc/{id}", &[], local))
        .expect("routes");
    let router = mount(
        router,
        &upstream,
        (descriptors().expect("descriptors"), stripes),
        Duration::from_secs(1),
        1 << 20,
    );
    let config = BudgetConfig::new(1 << 28)
        .with_pool(Pool::RequestBodies, 16 << 20)
        .expect("pool");
    let budget = MemoryBudget::new(&config);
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
        store: Arc::clone(&store),
        server,
        upstream,
        descriptors: descriptors()
            .expect("descriptors")
            .record_changes_in(ChangeStripes::new(Arc::clone(&store), "").expect("stripes")),
        _budget: budget,
    }
}

fn send(node: &Node, raw: &str) -> String {
    let mut socket = TcpStream::connect(node.server.local_addr()).expect("connect");
    socket.write_all(raw.as_bytes()).expect("write");
    let mut got = Vec::new();
    let mut buf = [0u8; 4096];
    // The node closes each connection: read until it does.
    while let Ok(n) = socket.read(&mut buf) {
        if n == 0 {
            break;
        }
        got.extend_from_slice(&buf[..n]);
    }
    String::from_utf8_lossy(&got).into_owned()
}

pub(super) fn set_upstream(node: &Node, origin: &str) {
    set_upstream_with(node, origin, &[]);
}

/// [`set_upstream`], with other `serverless.stock.*` settings.
pub(super) fn set_upstream_with(node: &Node, origin: &str, more: &[(&'static str, &str)]) {
    let mut held: BTreeMap<&'static str, String> =
        [("serverless.stock.upstream", origin.to_owned())].into();
    held.extend(more.iter().map(|(k, v)| (*k, (*v).to_owned())));
    node.upstream.apply(&Held(held));
}

/// A search with a YAML body, which only the stock cluster takes.
const SEARCH: &str = "GET /stock-logs/_search?q=x HTTP/1.1\r\nAuthorization: Basic dTpw\r\nContent-Type: application/yaml\r\nContent-Length: 10\r\nConnection: close\r\n\r\nquery: {}\n";
/// The same search as a route of this node takes it.
const LOCAL: &str = "GET /stock-logs/_search HTTP/1.1\r\nConnection: close\r\n\r\n";

/// Object-store reads made so far.
fn reads(node: &Node) -> u64 {
    let meter = node.store.meter();
    meter
        .count(oss_blob::S3Op::Get)
        .saturating_add(meter.count(oss_blob::S3Op::GetRange))
}

#[test]
fn without_an_upstream_every_request_is_served_here_and_reads_nothing() {
    let node = node();
    let before = reads(&node);
    assert!(send(&node, LOCAL).contains(r#""served":"here""#));
    assert_eq!(reads(&node), before, "no lookup without an upstream");
}

#[test]
fn reads_of_a_held_name_read_no_register_once_it_is_kept() {
    let node = node();
    let (origin, _seen) = stock();
    set_upstream(&node, &origin);
    let mut buf = vec![0u8; 4096];
    node.descriptors
        .create(&IndexRecord::new("stock-logs", "u", 1), 1, &mut buf)
        .expect("create");
    assert!(send(&node, LOCAL).contains(r#""served":"here""#));
    let warm = reads(&node);
    for _ in 0..20 {
        assert!(send(&node, LOCAL).contains(r#""served":"here""#));
    }
    assert!(
        reads(&node).saturating_sub(warm) <= 1,
        "at most one stripe read in the window, never a register a request"
    );
}

#[test]
fn a_read_of_an_unheld_name_reaches_the_stock_cluster_as_sent() {
    let node = node();
    let (origin, seen) = stock();
    set_upstream(&node, &origin);
    let answer = send(&node, SEARCH);
    assert!(answer.starts_with("HTTP/1.1 207"), "{answer}");
    assert!(
        answer.to_ascii_lowercase().contains("x-stock: 1"),
        "{answer}"
    );
    assert!(answer.contains(r#""served":"stock""#), "{answer}");
    let got = seen.join().expect("stock node");
    assert!(
        got.starts_with("GET /stock-logs/_search?q=x HTTP/1.1"),
        "{got}"
    );
    assert!(got.contains("Basic dTpw"), "credentials go as sent: {got}");
    assert!(
        got.to_ascii_lowercase()
            .contains("content-type: application/yaml")
    );
    assert!(got.ends_with("query: {}\n"), "{got}");
}

#[test]
fn a_held_name_is_served_here() {
    let node = node();
    let (origin, _seen) = stock();
    set_upstream(&node, &origin);
    let mut buf = vec![0u8; 4096];
    node.descriptors
        .create(&IndexRecord::new("stock-logs", "u", 1), 1, &mut buf)
        .expect("create");
    assert!(send(&node, LOCAL).contains(r#""served":"here""#));
}

/// A stock node stand-in: the question whether it holds a name answers the
/// status `heads` gives the name, else 404, a `200` naming the default
/// pipeline `by-date` for a name starting `piped`; anything else 201.
/// Every request it is sent is recorded, its head and body.
fn stock_answering(heads: &'static [(&'static str, u16)]) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let origin = format!("http://{}", listener.local_addr().expect("addr"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let Ok(mut socket) = socket else { return };
            let got = String::from_utf8_lossy(&read_request(&mut socket)).into_owned();
            let line = got.lines().next().unwrap_or("").to_owned();
            let mut asked = None;
            let status = match line.split(' ').collect::<Vec<_>>()[..] {
                ["GET", path, _] if path.contains("/_settings/index.default_pipeline") => {
                    let name = path
                        .trim_start_matches('/')
                        .split('/')
                        .next()
                        .unwrap_or("")
                        .to_owned();
                    let status = heads
                        .iter()
                        .find(|(n, _)| *n == name)
                        .map_or(404, |(_, s)| *s);
                    asked = Some(name);
                    status
                }
                _ => 201,
            };
            log.lock().expect("log").push(got);
            let body = match (status, asked) {
                (201, _) => r#"{"served":"stock"}"#.to_owned(),
                (200, Some(name)) if name.starts_with("piped") => {
                    format!(r#"{{"{name}":{{"settings":{{"index.default_pipeline":"by-date"}}}}}}"#)
                }
                (200, Some(name)) => format!(
                    r#"{{"{name}":{{"settings":{{}},"defaults":{{"index.default_pipeline":"_none"}}}}}}"#
                ),
                _ => String::new(),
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

/// The request line asking the stand-in whether it holds `name`.
fn asked(name: &str) -> String {
    format!(
        "GET /{name}/_settings/index.default_pipeline?flat_settings=true&expand_wildcards=all&include_defaults=true HTTP/1.1"
    )
}

/// The request lines a stand-in was sent.
fn lines(seen: &Mutex<Vec<String>>) -> Vec<String> {
    seen.lock()
        .expect("seen")
        .iter()
        .map(|r| r.lines().next().unwrap_or("").to_owned())
        .collect()
}

fn put(name: &str, auth: &str) -> String {
    format!(
        "PUT /{name}/_doc/1 HTTP/1.1\r\n{auth}Content-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
    )
}

#[test]
fn a_write_to_a_name_neither_home_holds_is_served_here_and_java_gets_no_write() {
    let node = node();
    let (origin, seen) = stock_answering(&[("java-logs", 200)]);
    set_upstream(&node, &origin);
    for _ in 0..3 {
        let answer = send(&node, &put("new-logs", ""));
        assert!(answer.contains(r#""served":"here""#), "{answer}");
    }
    assert_eq!(
        lines(&seen),
        [asked("new-logs")],
        "one question, kept for the window, and no write"
    );
}

#[test]
fn a_write_to_a_name_java_holds_is_sent_there_with_its_credentials() {
    let node = node();
    let (origin, seen) = stock_answering(&[("java-logs", 200)]);
    set_upstream(&node, &origin);
    for _ in 0..2 {
        let answer = send(&node, &put("java-logs", "Authorization: Basic dTpw\r\n"));
        assert!(answer.starts_with("HTTP/1.1 201"), "{answer}");
        assert!(answer.contains(r#""served":"stock""#), "{answer}");
    }
    assert_eq!(
        lines(&seen),
        [
            asked("java-logs"),
            "PUT /java-logs/_doc/1 HTTP/1.1".to_owned(),
            "PUT /java-logs/_doc/1 HTTP/1.1".to_owned()
        ]
    );
    for request in seen.lock().expect("seen").iter() {
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: basic dtpw"),
            "the question and each write carry the client's credentials: {request}"
        );
    }
}

#[test]
fn a_settings_update_never_reaches_java_so_no_release_mark_is_set_through_here() {
    let node = node();
    let (origin, seen) = stock_answering(&[("java-logs", 200)]);
    set_upstream(&node, &origin);
    let body = r#"{"index.routing.allocation.exclude.oss_release":"u:r1"}"#;
    for path in [
        "/java-logs/_settings",
        "/java-logs,other/_settings",
        "/java-*/_settings",
        "/_all/_settings",
        "/_settings",
    ] {
        let answer = send(
            &node,
            &format!(
                "PUT {path} HTTP/1.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ),
        );
        assert!(!answer.starts_with("HTTP/1.1 2"), "{path}: {answer}");
    }
    assert!(
        lines(&seen).is_empty(),
        "Java is asked nothing: {:?}",
        lines(&seen)
    );
}

#[test]
fn a_write_to_a_name_the_catalog_holds_never_asks_java() {
    let node = node();
    let (origin, seen) = stock_answering(&[("java-logs", 200)]);
    set_upstream(&node, &origin);
    let mut buf = vec![0u8; 4096];
    node.descriptors
        .create(&IndexRecord::new("java-logs", "u", 1), 1, &mut buf)
        .expect("create");
    let answer = send(&node, &put("java-logs", ""));
    assert!(answer.contains(r#""served":"here""#), "{answer}");
    assert!(lines(&seen).is_empty(), "the catalog wins");
}

#[test]
fn a_name_the_catalog_cannot_be_read_for_is_refused_not_guessed() {
    let node = node();
    let (origin, seen) = stock_answering(&[("java-logs", 200)]);
    set_upstream(&node, &origin);
    node.upstream.apply(&Held(
        [
            ("serverless.stock.upstream", origin.clone()),
            ("serverless.stock.catalog_reads_per_second", "1".to_owned()),
        ]
        .into(),
    ));
    assert!(send(&node, &put("first", "")).contains(r#""served":"here""#));
    let answer = send(&node, &put("second", ""));
    assert!(answer.starts_with("HTTP/1.1 429"), "{answer}");
    assert!(answer.contains("catalog_reads_per_second"), "{answer}");
    let read = send(
        &node,
        "GET /third/_search HTTP/1.1\r\nConnection: close\r\n\r\n",
    );
    assert!(read.starts_with("HTTP/1.1 429"), "a read too: {read}");
    assert_eq!(lines(&seen), [asked("first")]);
}

#[test]
fn a_stock_cluster_that_takes_no_connection_is_a_named_503() {
    let node = node();
    let port = TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("addr")
        .port();
    set_upstream(&node, &format!("http://127.0.0.1:{port}"));
    let answer = send(&node, SEARCH);
    assert!(answer.starts_with("HTTP/1.1 503"), "{answer}");
    assert!(
        answer.contains("stock_forward_unavailable_exception"),
        "{answer}"
    );
    // Cleared, the node serves the read itself again.
    set_upstream(&node, "");
    assert!(send(&node, LOCAL).contains(r#""served":"here""#));
}

#[test]
fn only_an_origin_is_an_upstream() {
    assert_eq!(parse_origin(""), Ok(None));
    assert_eq!(
        parse_origin("https://stock.internal:9200/"),
        Ok(Some("https://stock.internal:9200".to_owned()))
    );
    assert_eq!(
        parse_origin("http://10.0.0.1:9200"),
        Ok(Some("http://10.0.0.1:9200".to_owned()))
    );
    for bad in [
        "stock:9200",
        "ftp://stock",
        "http://",
        "http://u:p@stock:9200",
        "http://stock:9200/path",
        "http://stock:9200?x",
        "http://st ock",
    ] {
        assert!(parse_origin(bad).is_err(), "{bad}");
    }
}

#[test]
fn a_refused_origin_sends_nothing() {
    let node = node();
    set_upstream(&node, "http://u:p@stock:9200");
    assert!(send(&node, LOCAL).contains(r#""served":"here""#));
}

#[test]
fn a_read_naming_one_index_of_each_home_is_refused_and_sends_nothing() {
    let node = node();
    let (origin, seen) = stock_answering(&[]);
    set_upstream(&node, &origin);
    let mut buf = vec![0u8; 4096];
    node.descriptors
        .create(&IndexRecord::new("own-logs", "u", 1), 1, &mut buf)
        .expect("create");
    let answer = send(
        &node,
        "GET /own-logs,java-logs/_search HTTP/1.1\r\nConnection: close\r\n\r\n",
    );
    assert!(answer.starts_with("HTTP/1.1 400"), "{answer}");
    assert!(
        answer.contains("[own-logs]") && answer.contains("[java-logs]"),
        "names both: {answer}"
    );
    assert!(lines(&seen).is_empty());
}

#[path = "write_tests.rs"]
mod writes;
