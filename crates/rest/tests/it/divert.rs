//! The divert through a real server: a request its divert claims goes to
//! the divert's handler before the guard, the authorizer and the content
//! checks, its body unread and its answer unfiltered; any other request is
//! routed, guarded and checked as before.

use crate::support;

use std::sync::Arc;

use oss_rest::{
    Admission, Authorization, Authorizer, Denial, Divert, Diverting, Exception, Guard, JSON,
    Method, Request, Response, RestError, Router, Verdict,
};
use support::{Client, small, start};

/// Answers a JSON body naming the request's path, content type, body size
/// and authorization header.
fn echo(req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
    let media = req.header("content-type").unwrap_or_default().to_owned();
    let auth = req.header("authorization").unwrap_or_default().to_owned();
    let path = req.raw_path().to_owned();
    let mut bytes = 0usize;
    while let Some(c) = req.body().next_chunk()? {
        bytes = bytes.saturating_add(c.len());
    }
    let body = serde_json::json!({
        "diverted": path, "media": media, "bytes": bytes, "auth": auth, "keep": 1
    });
    resp.send(200, JSON, body.to_string().as_bytes())
}

fn local(_: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
    resp.send(200, JSON, br#"{"local":true,"b":2}"#)
}

/// Claims every path under `/stock`, a `PUT` only with credentials, and
/// nothing whose query asks for `local`.
struct Stock;

impl Divert for Stock {
    fn diverts(&self, req: &Diverting<'_>) -> Result<bool, RestError> {
        if req.path().starts_with("/busy") {
            return Err(RestError::exception(
                429,
                Exception::new("rejected_execution_exception", "busy"),
            ));
        }
        Ok(req.path().starts_with("/stock")
            && (req.method() != Method::Put || req.header("authorization").is_some())
            && !req.query().split('&').any(|p| p == "local"))
    }
}

/// Refuses everything: a diverted request never meets it.
struct Closed;

impl Authorizer for Closed {
    fn authorize(&self, _: &Authorization<'_>) -> Option<Denial> {
        Some(Denial {
            status: 403,
            content_type: JSON,
            body: r#"{"denied":true}"#.to_owned(),
            challenge: None,
        })
    }
}

impl Guard for Closed {
    fn admit(&self, _: &Admission<'_>) -> Verdict {
        Verdict::Deny(Denial {
            status: 401,
            content_type: JSON,
            body: r#"{"closed":true}"#.to_owned(),
            challenge: None,
        })
    }
}

fn routes() -> Router {
    Router::new()
        .route(Method::Get, "/{index}/_search", &[], local)
        .and_then(|r| r.route(Method::Put, "/{index}/_doc/{id}", &[], local))
        .expect("routes")
}

fn request(method: &str, path: &str, media: &str, body: &[u8], extra: &str) -> Vec<u8> {
    let mut raw = format!(
        "{method} {path} HTTP/1.1\r\nContent-Type: {media}\r\nContent-Length: {}\r\n{extra}\r\n",
        body.len()
    )
    .into_bytes();
    raw.extend_from_slice(body);
    raw
}

#[test]
fn a_diverted_request_skips_the_route_and_its_checks() {
    let server = start(small(), routes().with_divert(Arc::new(Stock), echo));
    let mut c = Client::connect(server.local_addr());
    let r = c.request(&request(
        "GET",
        "/stock-a/_search?filter_path=keep",
        "application/yaml",
        b"query: {}\n",
        "",
    ));
    assert_eq!(r.status, 200, "{:?}", String::from_utf8_lossy(&r.body));
    assert_eq!(r.json()["diverted"], "/stock-a/_search");
    assert_eq!(r.json()["media"], "application/yaml");
    assert_eq!(r.json()["bytes"], 10);
    assert!(r.json().get("auth").is_some(), "the answer is not filtered");

    // A path no route has is diverted too, rather than refused.
    let mut c = Client::connect(server.local_addr());
    let r = c.request(&request(
        "POST",
        "/stock-a/_plugin_api",
        "application/json",
        b"{}",
        "",
    ));
    assert_eq!(r.json()["diverted"], "/stock-a/_plugin_api");

    // The divert sees the headers: a PUT without credentials stays local.
    let mut c = Client::connect(server.local_addr());
    let r = c.request(&request(
        "PUT",
        "/stock-a/_doc/1",
        "application/json",
        b"{}",
        "",
    ));
    assert_eq!(r.json()["local"], true);
    let mut c = Client::connect(server.local_addr());
    let r = c.request(&request(
        "PUT",
        "/stock-a/_doc/1",
        "application/json",
        b"{}",
        "Authorization: Basic eDp5\r\n",
    ));
    assert_eq!(r.json()["auth"], "Basic eDp5");

    // The divert sees the query: a claimed path that asks for `local` is
    // routed here, where the route refuses the parameter it does not take.
    let mut c = Client::connect(server.local_addr());
    let r = c.request(b"GET /stock-a/_search?pretty&local HTTP/1.1\r\n\r\n");
    assert_eq!(r.status, 400, "{:?}", String::from_utf8_lossy(&r.body));
    assert!(r.json().get("diverted").is_none());

    // What the divert does not claim is routed, checked and filtered.
    let mut c = Client::connect(server.local_addr());
    let r = c.request(b"GET /mine/_search?filter_path=local HTTP/1.1\r\n\r\n");
    assert_eq!(String::from_utf8_lossy(&r.body), r#"{"local":true}"#);
    let mut c = Client::connect(server.local_addr());
    let r = c.request(&request(
        "GET",
        "/mine/_search",
        "application/yaml",
        b"a: 1\n",
        "",
    ));
    assert_eq!(r.status, 406);
}

#[test]
fn a_diverted_request_never_meets_the_guard() {
    let router = routes()
        .with_guard(Arc::new(Closed))
        .with_divert(Arc::new(Stock), echo);
    let server = start(small(), router);
    let mut c = Client::connect(server.local_addr());
    let r = c.request(b"GET /stock-b/_search HTTP/1.1\r\n\r\n");
    assert_eq!(r.status, 200, "{:?}", String::from_utf8_lossy(&r.body));
    assert_eq!(r.json()["diverted"], "/stock-b/_search");
    let mut c = Client::connect(server.local_addr());
    let r = c.request(b"GET /mine/_search HTTP/1.1\r\n\r\n");
    assert_eq!(r.status, 401);
}

#[test]
fn a_divert_that_refuses_answers_before_the_guard() {
    let router = routes()
        .with_guard(Arc::new(Closed))
        .with_divert(Arc::new(Stock), echo);
    let server = start(small(), router);
    let mut c = Client::connect(server.local_addr());
    let r = c.request(&request(
        "POST",
        "/busy/_bulk",
        "application/json",
        b"{}\n",
        "",
    ));
    assert_eq!(r.status, 429, "{:?}", String::from_utf8_lossy(&r.body));
    assert_eq!(r.json()["error"]["type"], "rejected_execution_exception");
}

#[test]
fn a_diverted_request_never_meets_the_authorizer() {
    let router = routes()
        .with_authorizer(Arc::new(Closed))
        .with_divert(Arc::new(Stock), echo);
    let server = start(small(), router);
    let mut c = Client::connect(server.local_addr());
    let r = c.request(b"GET /stock-b/_search HTTP/1.1\r\n\r\n");
    assert_eq!(r.status, 200, "{:?}", String::from_utf8_lossy(&r.body));
    assert_eq!(r.json()["diverted"], "/stock-b/_search");
    let mut c = Client::connect(server.local_addr());
    let r = c.request(b"GET /mine/_search HTTP/1.1\r\n\r\n");
    assert_eq!(r.status, 403);
}

#[test]
fn without_a_divert_the_same_requests_are_routed_as_before() {
    let server = start(small(), routes());
    let mut c = Client::connect(server.local_addr());
    let r = c.request(b"GET /stock-a/_search HTTP/1.1\r\n\r\n");
    assert_eq!(r.json()["local"], true);
    let mut c = Client::connect(server.local_addr());
    let r = c.request(&request(
        "POST",
        "/stock-a/_plugin_api",
        "application/json",
        b"{}",
        "",
    ));
    assert_eq!(r.status, 400);
}

/// Claims every path under `/stock-first`.
struct First;

impl Divert for First {
    fn diverts(&self, req: &Diverting<'_>) -> Result<bool, RestError> {
        Ok(req.path().starts_with("/stock-first"))
    }
}

fn first(_: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
    resp.send(200, JSON, br#"{"first":true}"#)
}

#[test]
fn diverts_are_asked_in_the_order_they_were_added() {
    let server = start(
        small(),
        routes()
            .with_divert(Arc::new(First), first)
            .with_divert(Arc::new(Stock), echo),
    );
    let mut c = Client::connect(server.local_addr());
    // Both claim it: the first added takes it.
    let r = c.request(&request("GET", "/stock-first/_search", JSON, b"", ""));
    assert_eq!(r.json()["first"], true);
    // Only the second claims it.
    let r = c.request(&request("GET", "/stock-b/_search", JSON, b"", ""));
    assert_eq!(r.json()["diverted"], "/stock-b/_search");
    // The second's refusal answers when the first does not claim.
    let r = c.request(&request("GET", "/busy/_search", JSON, b"", ""));
    assert_eq!(r.status, 429);
    // Neither claims it: routed.
    let r = c.request(&request("GET", "/other/_search", JSON, b"", ""));
    assert_eq!(r.json()["local"], true);
}

#[test]
fn a_diverted_request_reads_no_parameter_a_routed_one_left_behind() {
    // One worker serves both requests, so the routed one's bound index
    // parameter, longer than the diverted path, is the worker's last.
    let config = oss_rest::ServerConfig {
        workers: 1,
        ..small()
    };
    let server = start(config, routes().with_divert(Arc::new(Stock), echo));
    let mut c = Client::connect(server.local_addr());
    let long = format!("/{}/_search", "a".repeat(64));
    let r = c.request(&request("GET", &long, JSON, b"", ""));
    assert_eq!(r.json()["local"], true);
    let r = c.request(&request("GET", "/stock", JSON, b"", ""));
    assert_eq!(r.status, 200, "{:?}", String::from_utf8_lossy(&r.body));
    assert_eq!(r.json()["diverted"], "/stock");
}
