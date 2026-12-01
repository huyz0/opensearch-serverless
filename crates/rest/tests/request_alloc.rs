//! Heap bytes and time per keep-alive request through the whole server: head
//! parse, route, query parameters, handler, response. Its own binary, because
//! the counting allocator is process-wide.
//!
//! `cargo test -p oss-rest --release --test request_alloc -- --ignored --nocapture`

// ARITH: bench counters over a short run cannot overflow.
#![allow(clippy::arithmetic_side_effects)]

mod support;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Instant;

use oss_rest::{JSON, Method, Request, Response, RestError, Router};
use oss_testkit::{CountingAllocator, PeakWindow, counting_allocator};
use support::{small, start};

#[global_allocator]
static ALLOC: CountingAllocator = counting_allocator();

fn search(req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
    let _ = req.path_param("index");
    let _ = req.param("size");
    let _ = req.header("user-agent");
    resp.send(200, JSON, b"{\"hits\":{\"total\":0}}")
}

/// A keep-alive request allocates nothing per request beyond noise from the
/// test's own threads: the bound is 64 bytes, the measure about 5.
#[test]
fn a_keep_alive_request_does_not_allocate() {
    let (_, bytes) = measure(20_000);
    assert!(bytes <= 64, "heap bytes per request: {bytes}");
}

#[test]
#[ignore = "timing report"]
fn request_cost() {
    let (us, bytes) = measure(50_000);
    println!("us/request={us:.1} heap bytes/request={bytes}");
}

fn measure(n: usize) -> (f64, usize) {
    let router = Router::new()
        .route(Method::Get, "/{index}/_search", &["size", "q"], search)
        .expect("route");
    let server = start(small(), router);
    let mut s = TcpStream::connect(server.local_addr()).expect("connects");
    let req = b"GET /logs-2026/_search?size=10&q=a%20b HTTP/1.1\r\nHost: t\r\nUser-Agent: bench\r\nAccept: */*\r\n\r\n";
    let mut buf = [0u8; 4096];
    let mut one = || {
        s.write_all(req).expect("sends");
        let mut got = 0;
        loop {
            got += s.read(&mut buf[got..]).expect("reads");
            if buf[..got].ends_with(b"}}") {
                break;
            }
        }
    };
    for _ in 0..2000 {
        one();
    }
    let window = PeakWindow::start(&ALLOC);
    let t = Instant::now();
    for _ in 0..n {
        one();
    }
    let el = t.elapsed();
    (
        el.as_secs_f64() * 1e6 / n as f64,
        window.allocated_bytes() / n,
    )
}
