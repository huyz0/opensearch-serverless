//! Sends spans to an OTLP/HTTP collector, usually a sidecar on this host.
//!
//! The request path only offers a span: a short lock and a push into a
//! bounded queue, and a full queue drops the span and counts it, so a slow or
//! dead collector never delays a request. One thread, started when an
//! endpoint is configured and ended when it is cleared, batches the queue
//! and posts it as OTLP JSON over plain HTTP. No span is written anywhere
//! else.

use crate::span::Span;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// Spans sent in one request at most.
const BATCH: usize = 256;
/// How long the thread waits for a batch to fill.
const FLUSH: Duration = Duration::from_secs(1);
/// Connect, write and read time allowed one request.
const TIMEOUT: Duration = Duration::from_secs(3);

static QUEUE_SPANS: AtomicUsize = AtomicUsize::new(2_048);
static EXPORTED: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);

/// Where the collector listens.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Endpoint {
    host: String,
    port: u16,
    path: String,
}

impl Endpoint {
    /// Parses `http://host[:port][/path]`; the traces path `/v1/traces` is
    /// added when the URL names none. `https` is not spoken: the collector
    /// is a sidecar.
    ///
    /// # Errors
    ///
    /// Text saying what is wrong with `url`.
    pub fn parse(url: &str) -> Result<Self, String> {
        let rest = url
            .trim()
            .strip_prefix("http://")
            .ok_or("the OTLP endpoint must start with http://")?;
        let (authority, path) = rest.split_once('/').map_or((rest, ""), |(a, p)| (a, p));
        let (host, port) = match authority.rsplit_once(':') {
            Some((h, p)) => (
                h,
                p.parse::<u16>()
                    .map_err(|_| "the OTLP endpoint's port is not a number")?,
            ),
            None => (authority, 80),
        };
        if host.is_empty() || host.contains(['@', ' ']) {
            return Err("the OTLP endpoint names no host".to_owned());
        }
        let path = if path.is_empty() {
            "/v1/traces".to_owned()
        } else {
            format!("/{path}")
        };
        Ok(Self {
            host: host.to_owned(),
            port,
            path,
        })
    }
}

struct State {
    queue: VecDeque<Span>,
    endpoint: Option<Endpoint>,
    running: bool,
}

static STATE: Mutex<State> = Mutex::new(State {
    queue: VecDeque::new(),
    endpoint: None,
    running: false,
});
static WAKE: Condvar = Condvar::new();

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sets the collector, starting the export thread; `None` stops the thread
/// and discards what is queued.
pub fn configure(endpoint: Option<Endpoint>) {
    let mut st = state();
    if endpoint.is_none() {
        st.queue.clear();
    }
    let start = endpoint.is_some() && !st.running;
    st.endpoint = endpoint;
    if start {
        st.running = true;
        let spawned = std::thread::Builder::new()
            .name("oss-trace-export".to_owned())
            .spawn(run);
        if spawned.is_err() {
            st.running = false;
            st.endpoint = None;
        }
    }
    drop(st);
    WAKE.notify_all();
}

/// Sets how many spans the queue holds; a full queue drops new spans.
pub fn set_queue_spans(spans: usize) {
    QUEUE_SPANS.store(spans, Ordering::Relaxed);
}

/// The configured endpoint.
pub fn current() -> Option<Endpoint> {
    state().endpoint.clone()
}

/// Whether an endpoint is configured.
pub fn exporting() -> bool {
    state().endpoint.is_some()
}

/// Queues `span` for export; drops and counts it when the queue is full.
/// Never blocks beyond a short lock.
pub(crate) fn offer(span: &Span) {
    let mut st = state();
    if st.endpoint.is_none() {
        return;
    }
    if st.queue.len() >= QUEUE_SPANS.load(Ordering::Relaxed) {
        DROPPED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    st.queue.push_back(span.clone());
    let full = st.queue.len() >= BATCH;
    drop(st);
    if full {
        WAKE.notify_one();
    }
}

/// Spans dropped because the queue was full.
pub fn dropped() -> u64 {
    DROPPED.load(Ordering::Relaxed)
}

/// Spans the collector accepted.
pub fn exported() -> u64 {
    EXPORTED.load(Ordering::Relaxed)
}

/// Spans lost to a failed request.
pub fn failed() -> u64 {
    FAILED.load(Ordering::Relaxed)
}

/// Spans waiting to be sent.
pub fn queued() -> usize {
    state().queue.len()
}

fn run() {
    loop {
        let (batch, endpoint) = {
            let mut st = state();
            if st.queue.is_empty() && st.endpoint.is_some() {
                st = WAKE
                    .wait_timeout(st, FLUSH)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
            let Some(endpoint) = st.endpoint.clone() else {
                st.running = false;
                return;
            };
            let take = st.queue.len().min(BATCH);
            (st.queue.drain(..take).collect::<Vec<_>>(), endpoint)
        };
        if batch.is_empty() {
            continue;
        }
        let node = crate::log::node().unwrap_or_default();
        let sent = post(&endpoint, crate::otlp::render(&batch, node).as_bytes());
        let spans = batch.len() as u64;
        match sent {
            Ok(()) => EXPORTED.fetch_add(spans, Ordering::Relaxed),
            Err(_) => FAILED.fetch_add(spans, Ordering::Relaxed),
        };
    }
}

fn post(endpoint: &Endpoint, body: &[u8]) -> Result<(), String> {
    let addr = (endpoint.host.as_str(), endpoint.port)
        .to_socket_addrs()
        .map_err(|e| e.to_string())?
        .next()
        .ok_or("the collector's host has no address")?;
    let mut stream = TcpStream::connect_timeout(&addr, TIMEOUT).map_err(|e| e.to_string())?;
    let _ = stream.set_write_timeout(Some(TIMEOUT));
    let _ = stream.set_read_timeout(Some(TIMEOUT));
    let head = format!(
        "POST {} HTTP/1.1\r\nHost: {}:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        endpoint.path,
        endpoint.host,
        endpoint.port,
        body.len()
    );
    stream
        .write_all(head.as_bytes())
        .map_err(|e| e.to_string())?;
    stream.write_all(body).map_err(|e| e.to_string())?;
    let mut reply = [0u8; 64];
    let n = stream.read(&mut reply).map_err(|e| e.to_string())?;
    let line = std::str::from_utf8(reply.get(..n).unwrap_or_default()).unwrap_or_default();
    match line.split(' ').nth(1) {
        Some(code) if code.starts_with('2') => Ok(()),
        _ => Err(format!(
            "the collector answered [{}]",
            line.lines().next().unwrap_or_default()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::span::Kind;
    use crate::trace::{SpanId, TraceId};
    use std::net::TcpListener;
    use std::sync::mpsc::sync_channel;
    use std::time::Instant;

    /// The exporter is process-wide: these tests take turns.
    static TURN: Mutex<()> = Mutex::new(());

    fn span(trace: &str) -> Span {
        Span {
            trace_id: TraceId::parse(trace).expect("trace"),
            span_id: SpanId([3; 8]),
            parent_id: None,
            name: "rest.request",
            detail: "GET".to_owned(),
            kind: Kind::Server,
            node: "n1".to_owned(),
            start_unix_nanos: 1,
            duration_nanos: 2,
            attrs: Vec::new(),
            error: false,
        }
    }

    /// A collector answering every request with `status`, forwarding each
    /// request's text.
    fn collector(status: &'static str) -> (u16, std::sync::mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
        let port = listener.local_addr().expect("addr").port();
        let (tx, rx) = sync_channel(64);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut text = Vec::new();
                let mut buf = [0u8; 4096];
                let wanted = loop {
                    let n = stream.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        break None;
                    }
                    text.extend_from_slice(&buf[..n]);
                    let s = String::from_utf8_lossy(&text).into_owned();
                    if let Some((head, body)) = s.split_once("\r\n\r\n") {
                        let len = head
                            .lines()
                            .find_map(|l| l.strip_prefix("Content-Length: "))
                            .and_then(|v| v.parse::<usize>().ok())
                            .unwrap_or(0);
                        if body.len() >= len {
                            break Some(s);
                        }
                    }
                };
                let _ = stream.write_all(
                    format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n").as_bytes(),
                );
                if let Some(s) = wanted {
                    let _ = tx.send(s);
                }
            }
        });
        (port, rx)
    }

    #[test]
    fn endpoints_parse_and_refuse() {
        assert_eq!(
            Endpoint::parse("http://localhost:4318").expect("ok"),
            Endpoint {
                host: "localhost".into(),
                port: 4318,
                path: "/v1/traces".into()
            }
        );
        assert_eq!(
            Endpoint::parse("http://c/custom/path").expect("ok").path,
            "/custom/path"
        );
        assert_eq!(Endpoint::parse("http://c").expect("ok").port, 80);
        for bad in [
            "",
            "https://c:4318",
            "ftp://c",
            "http://",
            "http://:4318",
            "http://c:x",
            "http://u@c",
        ] {
            assert!(Endpoint::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn spans_reach_the_collector_as_otlp_json() {
        let _t = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        set_queue_spans(2_048);
        let (port, rx) = collector("200 OK");
        configure(Some(
            Endpoint::parse(&format!("http://127.0.0.1:{port}")).expect("ok"),
        ));
        let trace = "6bf92f3577b34da6a3ce929d0e0e4736";
        let before = exported();
        offer(&span(trace));
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut seen = None;
        while Instant::now() < deadline {
            if let Ok(text) = rx.recv_timeout(Duration::from_millis(200))
                && text.contains(trace)
            {
                seen = Some(text);
                break;
            }
        }
        let text = seen.expect("the collector got the span");
        assert!(text.starts_with("POST /v1/traces HTTP/1.1\r\n"), "{text}");
        assert!(text.contains("Content-Type: application/json"));
        assert!(text.contains("\"resourceSpans\""));
        // The counter moves after the collector has answered, so wait for it.
        let counted = Instant::now() + Duration::from_secs(10);
        while exported() <= before && Instant::now() < counted {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(exported() > before);
        configure(None);
        assert!(!exporting());
        assert_eq!(queued(), 0);
    }

    #[test]
    fn a_full_queue_drops_and_counts_without_blocking() {
        let _t = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        let (port, _rx) = collector("200 OK");
        set_queue_spans(0);
        configure(Some(
            Endpoint::parse(&format!("http://127.0.0.1:{port}")).expect("ok"),
        ));
        let before = dropped();
        let started = Instant::now();
        for _ in 0..100 {
            offer(&span("7bf92f3577b34da6a3ce929d0e0e4736"));
        }
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "an offer never waits on the collector"
        );
        assert!(dropped() - before >= 100);
        assert_eq!(queued(), 0);
        configure(None);
        set_queue_spans(2_048);
    }

    #[test]
    fn nothing_is_queued_without_an_endpoint() {
        let _t = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        configure(None);
        let before = dropped();
        offer(&span("8bf92f3577b34da6a3ce929d0e0e4736"));
        assert_eq!((queued(), dropped()), (0, before));
    }

    #[test]
    fn a_collector_that_refuses_or_is_gone_counts_failed_spans_and_the_thread_goes_on() {
        let _t = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        set_queue_spans(2_048);
        let (port, rx) = collector("503 Service Unavailable");
        configure(Some(
            Endpoint::parse(&format!("http://127.0.0.1:{port}")).expect("ok"),
        ));
        let before = failed();
        offer(&span("9bf92f3577b34da6a3ce929d0e0e4736"));
        let _ = rx.recv_timeout(Duration::from_secs(10));
        let deadline = Instant::now() + Duration::from_secs(10);
        while failed() == before && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(failed() > before, "a 503 loses the batch, counted");
        // A port nobody listens on.
        let closed = TcpListener::bind("127.0.0.1:0")
            .expect("binds")
            .local_addr()
            .expect("addr")
            .port();
        configure(Some(
            Endpoint::parse(&format!("http://127.0.0.1:{closed}")).expect("ok"),
        ));
        let before = failed();
        offer(&span("9bf92f3577b34da6a3ce929d0e0e4736"));
        let deadline = Instant::now() + Duration::from_secs(10);
        while failed() == before && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            failed() > before,
            "a refused connection loses the batch, counted"
        );
        configure(None);
    }
}
