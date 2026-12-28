#![allow(missing_docs)]
//! docs/specs/search-tasks AC-9: what the node sees of a client over HTTP/2.
//! The node learns a client went from its own connection to the front closing,
//! so a request whose body is sent must leave that connection open, and a
//! stream the client resets must close it.

use crate::support;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use h2::Reason;
use oss_edge::{Edge, EdgeConfig};
use support::{WORKERS, budget, h2c};

/// Whether the peer of `stream` has closed, by a non-blocking peek.
fn closed(stream: &TcpStream) -> bool {
    stream.set_nonblocking(true).expect("mode");
    let mut one = [0u8; 1];
    let seen = stream.peek(&mut one);
    stream.set_nonblocking(false).expect("mode");
    match seen {
        Ok(0) => true,
        Ok(_) => false,
        Err(e) => e.kind() != std::io::ErrorKind::WouldBlock,
    }
}

/// A stand-in for the node: reads one request with a body, watches the
/// connection for `watch`, answers when told to, and reports what it saw.
fn node(watch: Duration, answer: bool) -> (SocketAddr, mpsc::Receiver<bool>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let addr = listener.local_addr().expect("addr");
    let (tell, seen) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accepts");
        let mut got = Vec::new();
        let mut chunk = [0u8; 1024];
        // The head, then the declared 5 byte body.
        while !got.windows(4).any(|w| w == b"\r\n\r\n") || !got.ends_with(b"hello") {
            let n = stream.read(&mut chunk).expect("reads");
            assert!(n > 0, "the front closed before the request was sent");
            got.extend_from_slice(&chunk[..n]);
        }
        let started = Instant::now();
        let mut went = false;
        while started.elapsed() < watch && !went {
            went = closed(&stream);
            std::thread::sleep(Duration::from_millis(10));
        }
        tell.send(went).expect("told");
        if answer {
            stream
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok")
                .expect("answers");
        }
    });
    (addr, seen)
}

fn config(upstream: SocketAddr) -> EdgeConfig {
    let mut c = EdgeConfig::new(upstream, WORKERS);
    c.h2c = Some("127.0.0.1:0".parse().expect("addr"));
    c
}

async fn post(
    send: &mut h2::client::SendRequest<Bytes>,
) -> (h2::client::ResponseFuture, h2::SendStream<Bytes>) {
    let request = http::Request::builder()
        .method("POST")
        .uri("http://example:9200/logs/_search")
        .header("content-length", "5")
        .body(())
        .expect("request");
    let (response, mut stream) = send.send_request(request, false).expect("sent");
    stream
        .send_data(Bytes::from_static(b"hello"), true)
        .expect("body");
    (response, stream)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_whose_body_was_sent_does_not_look_closed_while_it_waits() {
    let (upstream, seen) = node(Duration::from_millis(500), true);
    let edge = Edge::start(config(upstream), &budget(64 << 20)).expect("starts");
    let mut send = h2c(edge.h2c_addr().expect("bound")).await;
    let (response, _stream) = post(&mut send).await;
    let went = tokio::task::spawn_blocking(move || seen.recv().expect("seen"))
        .await
        .expect("joined");
    assert!(!went, "the front closed its connection to the node early");
    let response = response.await.expect("answered");
    assert_eq!(response.status(), 200);
    edge.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_the_client_resets_closes_the_connection_to_the_node() {
    let (upstream, seen) = node(Duration::from_secs(10), false);
    let edge = Edge::start(config(upstream), &budget(64 << 20)).expect("starts");
    let mut send = h2c(edge.h2c_addr().expect("bound")).await;
    let (_response, mut stream) = post(&mut send).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    stream.send_reset(Reason::CANCEL);
    let went = tokio::task::spawn_blocking(move || seen.recv().expect("seen"))
        .await
        .expect("joined");
    assert!(went, "the node never saw the client go");
    edge.shutdown();
}
