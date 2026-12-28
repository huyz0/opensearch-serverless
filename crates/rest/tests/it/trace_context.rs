//! A request's trace context is set for its handler and returned in
//! `traceparent` (docs/specs/request-tracing, AC-2).

use crate::support;

use oss_rest::{JSON, Method, Request, Response, RestError, Router};
use support::{Client, small, start};

fn who(_: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
    let body = oss_obs::context::with_current(|ctx| {
        let ctx = ctx.expect("a context is set for the handler");
        format!(
            "{{\"trace\":\"{}\",\"opaque\":\"{}\",\"sampled\":{}}}",
            ctx.trace_id, ctx.opaque_id, ctx.sampled
        )
    });
    resp.send(200, JSON, body.as_bytes())
}

fn server() -> oss_rest::Server {
    let router = Router::new()
        .route(Method::Get, "/who", &[], who)
        .expect("route");
    start(small(), router)
}

const TRACE: &str = "4bf92f3577b34da6a3ce929d0e0e4736";

#[test]
fn an_incoming_traceparent_is_adopted_and_returned() {
    let server = server();
    let mut c = Client::connect(server.local_addr());
    let raw = format!(
        "GET /who HTTP/1.1\r\ntraceparent: 00-{TRACE}-00f067aa0ba902b7-01\r\nX-Opaque-Id: op-7\r\n\r\n"
    );
    let r = c.request(raw.as_bytes());
    assert_eq!(r.json()["trace"], TRACE);
    assert_eq!(r.json()["opaque"], "op-7");
    assert_eq!(r.json()["sampled"], true);
    let back = r.header("traceparent").expect("returned");
    assert!(back.starts_with(&format!("00-{TRACE}-")), "{back}");
    assert!(back.ends_with("-01"), "{back}");
    server.shutdown();
}

#[test]
fn a_request_without_one_gets_a_fresh_trace_each_time() {
    let server = server();
    let mut c = Client::connect(server.local_addr());
    let a = c.request(b"GET /who HTTP/1.1\r\n\r\n");
    let b = c.request(b"GET /who HTTP/1.1\r\nTraceparent: garbage\r\n\r\n");
    assert_ne!(a.json()["trace"], b.json()["trace"]);
    assert_eq!(a.json()["sampled"], false);
    let header = a.header("traceparent").expect("returned");
    assert!(
        header.contains(a.json()["trace"].as_str().expect("text")),
        "{header}"
    );
    server.shutdown();
}

#[test]
fn a_connection_does_not_leak_one_request_context_into_the_next() {
    let server = server();
    let mut c = Client::connect(server.local_addr());
    let first = c.request(b"GET /who HTTP/1.1\r\nX-Opaque-Id: one\r\n\r\n");
    let second = c.request(b"GET /who HTTP/1.1\r\n\r\n");
    assert_eq!(first.json()["opaque"], "one");
    assert_eq!(second.json()["opaque"], "");
    server.shutdown();
}
