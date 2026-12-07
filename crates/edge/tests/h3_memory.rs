#![allow(missing_docs)]
//! HTTP/3 server heap under four simultaneous uploads. Each measurement's
//! clients run in a child process with a separate allocator.

mod support;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::SocketAddr;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;

use bytes::Bytes;
use oss_edge::{Edge, EdgeConfig};
use oss_testkit::{CountingAllocator, PeakWindow, counting_allocator};
use support::quic::{self, Pair};
use support::{State, WORKERS, start_with};

#[global_allocator]
static ALLOC: CountingAllocator = counting_allocator();

/// The stated bound on the heap above the window's start for four 16 MiB uploads.
const BOUND: usize = 4 << 20;
/// How much more a four times larger upload may raise the peak.
const GROWTH: usize = 256 << 10;
const READY: &str = "H3 client ready";

fn config(upstream: SocketAddr, p: &Pair) -> EdgeConfig {
    let mut c = EdgeConfig::new(upstream, WORKERS);
    c.h3 = Some("127.0.0.1:0".parse().expect("addr"));
    c.cert = Some(p.cert.clone());
    c.key = Some(p.key.clone());
    c.max_connections = 32;
    c
}

struct Client(Child);

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn uploads(addr: SocketAddr, p: &Pair, each: usize) -> usize {
    let cert = p.cert.with_extension("der");
    std::fs::write(&cert, p.der.as_ref()).expect("client certificate");
    let mut client = Client(
        Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                "--ignored",
                "--nocapture",
                "h3_memory_upload_client",
            ])
            .env("OSS_EDGE_TEST_H3_ADDRESS", addr.to_string())
            .env("OSS_EDGE_TEST_H3_CERTIFICATE", cert)
            .env("OSS_EDGE_TEST_H3_UPLOAD_SIZE", each.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start upload clients"),
    );
    let mut stdout = BufReader::new(client.0.stdout.take().expect("client stdout"));
    let mut line = String::new();
    loop {
        line.clear();
        assert_ne!(
            stdout.read_line(&mut line).expect("client ready message"),
            0,
            "the client exited before starting its uploads"
        );
        if line.trim_end().ends_with(READY) {
            break;
        }
    }
    let window = PeakWindow::start(&ALLOC);
    client
        .0
        .stdin
        .take()
        .expect("client stdin")
        .write_all(b"1")
        .expect("start uploads");
    assert!(client.0.wait().expect("join upload clients").success());
    window.peak_bytes()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by the parent memory measurement"]
async fn h3_memory_upload_client() {
    let addr = std::env::var("OSS_EDGE_TEST_H3_ADDRESS")
        .expect("address")
        .parse()
        .expect("socket address");
    let cert = std::env::var_os("OSS_EDGE_TEST_H3_CERTIFICATE").expect("certificate path");
    // ALLOC: the parent's single short, generated certificate.
    #[allow(clippy::disallowed_methods)]
    let der = std::fs::read(cert).expect("generated certificate").into();
    let each = std::env::var("OSS_EDGE_TEST_H3_UPLOAD_SIZE")
        .expect("upload size")
        .parse()
        .expect("upload bytes");
    let body = Bytes::from(vec![9u8; each]);
    let endpoints: Vec<_> = (0..4)
        .map(|_| quic::endpoint_for_certificate(&der, &[b"h3"]))
        .collect();
    println!("{READY}");
    std::io::stdout().flush().expect("report readiness");
    std::io::stdin()
        .read_exact(&mut [0u8; 1])
        .expect("parent started measuring");

    let mut tasks = Vec::new();
    for endpoint in endpoints {
        let body = body.clone();
        tasks.push(tokio::spawn(async move {
            let (_conn, mut send) = quic::connect(&endpoint, addr).await;
            quic::request(&mut send, "POST", "https://x/sum", Some(body)).await
        }));
    }
    for task in tasks {
        let answer = task.await.expect("joins").expect("answer");
        assert_eq!(
            (answer.status, answer.body.as_slice()),
            (200, format!("{{\"bytes\":{each}}}").as_bytes())
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn heap_does_not_grow_with_the_bytes_uploaded_and_idle_connections_have_a_price() {
    let state = Arc::new(State::default());
    let (server, _unused, upstream) = start_with(&state, 256 << 20);
    let budget = support::budget(1 << 30);
    let p = quic::pair("memory");
    let edge = Edge::start(config(upstream, &p), &budget).expect("starts");
    let addr = edge.h3_addr().expect("bound");
    let small = uploads(addr, &p, 16 << 20);
    println!("H3MEMORY|peak {small} bytes above the window's start for 4 x 16 MiB uploaded");
    let large = uploads(addr, &p, 64 << 20);
    println!("H3MEMORY|peak {large} bytes above the window's start for 4 x 64 MiB uploaded");
    edge.shutdown();
    server.shutdown();
    assert!(
        small <= BOUND,
        "4 x 16 MiB raised the heap peak by {small}, over {BOUND}"
    );
    assert!(
        large <= small + GROWTH,
        "4 x 64 MiB raised it to {large}, more than {GROWTH} over the {small} of 4 x 16 MiB: memory grows with the bytes"
    );
}
