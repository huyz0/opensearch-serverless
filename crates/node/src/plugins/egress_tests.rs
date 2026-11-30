//! The `egress` operation against a local target: what the target answers
//! is a status and nothing else, the address rules hold, and a redirect is
//! not followed.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::thread;

use oss_ext::egress::{EgressSink, Post};
use oss_ext::host::HostError;

use super::NodeEgress;
use crate::notifications_route::{Deliverer, EgressPolicy, Limits, system_lookup};

fn sink(allow_private: bool, port: u16) -> NodeEgress {
    let policy = EgressPolicy {
        allow_private,
        ports: vec![port],
        deny_hosts: Vec::new(),
    };
    NodeEgress::new(Arc::new(Deliverer::new(
        system_lookup(),
        policy,
        Limits::default(),
    )))
}

/// A target that answers one request with `reply` and gives back what it read.
fn target(reply: &'static str) -> (u16, thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let port = listener.local_addr().expect("addr").port();
    let handle = thread::spawn(move || {
        let (mut s, _) = listener.accept().expect("accepts");
        // Reads the head and then the body its content-length names.
        let mut got = Vec::new();
        let mut chunk = [0_u8; 1024];
        loop {
            let n = s.read(&mut chunk).unwrap_or(0);
            got.extend_from_slice(chunk.get(..n).unwrap_or_default());
            let text = String::from_utf8_lossy(&got).to_lowercase();
            let done = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                head.split("content-length: ")
                    .nth(1)
                    .and_then(|v| v.split("\r\n").next())
                    .and_then(|v| v.parse::<usize>().ok())
                    .is_some_and(|len| body.len() >= len)
            });
            if done || n == 0 {
                break;
            }
        }
        s.write_all(reply.as_bytes()).expect("writes");
        String::from_utf8_lossy(&got).into_owned()
    });
    (port, handle)
}

fn post(port: u16) -> Post {
    Post {
        url: format!("http://127.0.0.1:{port}/hook"),
        headers: vec![("x-plugin".to_owned(), "hook".to_owned())],
        body: b"{\"a\":1}".to_vec(),
    }
}

#[test]
fn a_target_that_answers_is_a_status_and_got_the_request() {
    let (port, seen) = target("HTTP/1.1 204 No Content\r\ncontent-length: 0\r\n\r\n");
    assert_eq!(sink(true, port).post(&post(port)), Ok(204));
    let request = seen.join().expect("target");
    assert!(request.starts_with("POST /hook "), "{request}");
    assert!(
        request.to_lowercase().contains("x-plugin: hook"),
        "{request}"
    );
    assert!(request.ends_with("{\"a\":1}"), "{request}");
}

#[test]
fn a_target_that_refuses_the_call_is_still_a_status() {
    let (port, seen) = target("HTTP/1.1 404 Not Found\r\ncontent-length: 4\r\n\r\nnope");
    assert_eq!(sink(true, port).post(&post(port)), Ok(404));
    seen.join().expect("target");
}

#[test]
fn a_loopback_target_is_denied_unless_the_operator_allows_private_hosts() {
    let (port, _seen) = target("HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n");
    assert_eq!(sink(false, port).post(&post(port)), Err(HostError::Denied));
}

#[test]
fn a_port_outside_the_policy_is_denied() {
    let (port, _seen) = target("HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n");
    assert_eq!(
        sink(true, port.wrapping_add(1)).post(&post(port)),
        Err(HostError::Denied)
    );
}

#[test]
fn a_redirect_is_a_status_and_is_not_followed() {
    let (port, seen) =
        target("HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:1/\r\ncontent-length: 0\r\n\r\n");
    assert_eq!(sink(true, port).post(&post(port)), Ok(302));
    seen.join().expect("target");
}

#[test]
fn a_url_that_does_not_parse_is_invalid() {
    let mut p = post(1);
    p.url = "not a url".to_owned();
    assert_eq!(sink(true, 1).post(&p), Err(HostError::Invalid));
}
