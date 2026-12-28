//! docs/specs/security-parity slice 3a: the edge preface through a running server, its time
//! bound, and a parked request keeping what the preface vouched for (ADR 0140).

// ARITH: small fixed sizes in a test; no overflow.
#![allow(clippy::arithmetic_side_effects)]

use crate::support;

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_rest::{
    Admission, Decision, Guard, JSON, Method, Request, Response, Router, SearchAdmission,
    ServerConfig, TrustedSecret, Verdict,
};
use support::{Client, get, small, start};

const SECRET: &str = "the-shared-secret";
const SIGNATURE: [u8; 12] = *b"\r\n\r\n\0\r\nQUIT\n";

/// A preface for 198.51.100.4:7000 over h2, vouched for by `secret`.
fn preface(secret: &str) -> Vec<u8> {
    let mut out = SIGNATURE.to_vec();
    out.extend_from_slice(&[0x21, 0x11, 0, 0]);
    out.extend_from_slice(&[198, 51, 100, 4, 0, 0, 0, 0]);
    out.extend_from_slice(&7000u16.to_be_bytes());
    out.extend_from_slice(&[0, 0]);
    out.push(0xE0);
    out.extend_from_slice(&u16::try_from(secret.len()).unwrap().to_be_bytes());
    out.extend_from_slice(secret.as_bytes());
    out.extend_from_slice(&[0xE2, 0, 1, 2]);
    let len = u16::try_from(out.len() - 16).unwrap();
    out[14..16].copy_from_slice(&len.to_be_bytes());
    out
}

/// Remembers the address each admitted request carried.
#[derive(Default)]
struct Seen(Mutex<Vec<String>>);

impl Guard for Seen {
    fn admit(&self, req: &Admission<'_>) -> Verdict {
        let addr = req
            .remote_address()
            .map_or_else(|| "-".to_owned(), |a| a.to_string());
        self.0.lock().expect("lock").push(addr);
        Verdict::Allow(None)
    }
}

/// Defers the first search once; afterwards everything runs.
#[derive(Default)]
struct DeferOnce(AtomicBool);

impl SearchAdmission for DeferOnce {
    fn decide(&self, _method: Option<Method>, path: &str) -> Decision {
        if path == "/p/_search" && !self.0.swap(true, Ordering::AcqRel) {
            return Decision::Defer(Arc::from("p"));
        }
        Decision::Run(None)
    }

    fn try_reserve(&self, _tenant: &str) -> Option<Box<dyn Send>> {
        Some(Box::new(()))
    }
}

fn server(config: ServerConfig, seen: &Arc<Seen>) -> oss_rest::Server {
    let ok = |_: &mut Request<'_>, r: &mut Response<'_>| r.send(200, JSON, b"{}");
    let router = Router::new()
        .route(Method::Get, "/ping", &[], ok)
        .expect("route")
        .route(Method::Get, "/{index}/_search", &[], ok)
        .expect("route")
        .with_search_admission(Arc::new(DeferOnce::default()))
        .with_guard(Arc::clone(seen) as Arc<dyn Guard>)
        .with_trusted_subject(TrustedSecret::new(SECRET));
    start(config, router)
}

fn queued() -> ServerConfig {
    ServerConfig {
        search_queue_size: 4,
        search_queue_wait: Duration::from_secs(10),
        ..small()
    }
}

// docs/specs/security-parity AC-15
#[test]
fn a_parked_request_keeps_the_address_its_connection_vouched_for() {
    let seen = Arc::new(Seen::default());
    let server = server(queued(), &seen);
    let mut c = Client::connect(server.local_addr());
    c.send(&preface(SECRET)).expect("preface");
    let r = c.request(&get("/p/_search"));
    assert_eq!(r.status, 200);
    assert_eq!(server.search_queue().deferred, 1, "the search was parked");
    let addrs = seen.0.lock().expect("lock").clone();
    // Admitted once before parking and once on the replay, both with the address.
    assert_eq!(addrs, vec!["198.51.100.4:7000"; 2], "{addrs:?}");
    // A later request on the same connection keeps it too.
    assert_eq!(c.request(&get("/ping")).status, 200);
    assert_eq!(
        seen.0.lock().expect("lock").last().map(String::as_str),
        Some("198.51.100.4:7000")
    );
    server.shutdown();
}

// docs/specs/security-parity AC-15
#[test]
fn plain_http_is_served_with_no_address_and_a_late_preface_is_not_one() {
    let seen = Arc::new(Seen::default());
    let config = ServerConfig {
        request_timeout: Duration::from_secs(1),
        ..small()
    };
    let server = server(config, &seen);
    let mut c = Client::connect(server.local_addr());
    assert_eq!(c.request(&get("/ping")).status, 200);
    // A preface after the first request is bytes of the HTTP stream, never facts.
    c.send(&preface(SECRET)).expect("sends");
    let _ = c.reply();
    assert_eq!(seen.0.lock().expect("lock").clone(), vec!["-".to_owned()]);
    server.shutdown();
}

// docs/specs/security-parity AC-15
#[test]
fn a_preface_with_the_wrong_secret_closes_the_connection_unanswered() {
    let seen = Arc::new(Seen::default());
    let server = server(small(), &seen);
    let mut c = Client::connect(server.local_addr());
    c.send(&preface("not-the-secret")).expect("sends");
    c.send(&get("/ping")).expect("sends");
    assert!(c.reply().is_err(), "no answer, the connection closes");
    assert!(seen.0.lock().expect("lock").is_empty());
    server.shutdown();
}

// docs/specs/security-parity AC-15
#[test]
fn a_trickled_preface_is_cut_off_at_the_request_timeout() {
    let seen = Arc::new(Seen::default());
    let config = ServerConfig {
        request_timeout: Duration::from_millis(400),
        ..small()
    };
    let server = server(config, &seen);
    let c = Client::connect(server.local_addr());
    let started = Instant::now();
    let bytes = preface(SECRET);
    let mut cut = false;
    for b in bytes.iter().cycle() {
        if c.writer().write_all(&[*b]).is_err() {
            cut = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
        if started.elapsed() > Duration::from_secs(5) {
            break;
        }
    }
    assert!(cut, "the server closed a preface trickled past its bound");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert!(seen.0.lock().expect("lock").is_empty());
    server.shutdown();
}
