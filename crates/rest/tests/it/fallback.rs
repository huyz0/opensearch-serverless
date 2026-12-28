//! The fallback route through a real server: what it takes passes through
//! as sent, any media type, and its answer is not filtered by `filter_path`;
//! a router without one answers as before.

use crate::support;

use oss_rest::{JSON, Method, Request, Response, RestError, Router};
use support::{Client, small, start};

/// Answers a JSON body naming the request's content type and body size.
fn echo(req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
    let media = req.header("content-type").unwrap_or_default().to_owned();
    let mut bytes = 0usize;
    while let Some(c) = req.body().next_chunk()? {
        bytes = bytes.saturating_add(c.len());
    }
    let body = serde_json::json!({"media": media, "bytes": bytes, "keep": 1});
    resp.send(200, JSON, body.to_string().as_bytes())
}

fn ok(_: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
    resp.send(200, JSON, br#"{"a":1,"b":2}"#)
}

fn routes() -> Router {
    Router::new()
        .route(Method::Get, "/_native", &[], ok)
        .and_then(|r| r.route(Method::Post, "/_native", &[], ok))
        .expect("routes")
}

fn post(path: &str, media: &str, body: &[u8]) -> Vec<u8> {
    let mut raw = format!(
        "POST {path} HTTP/1.1\r\nContent-Type: {media}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    raw.extend_from_slice(body);
    raw
}

#[test]
fn the_fallback_takes_any_media_type_and_leaves_filter_path_alone() {
    let server = start(small(), routes().with_fallback(echo));
    let mut c = Client::connect(server.local_addr());
    let r = c.request(&post(
        "/i/_doc?filter_path=keep",
        "application/yaml",
        b"a: 1\n",
    ));
    assert_eq!(r.status, 200, "{:?}", String::from_utf8_lossy(&r.body));
    assert_eq!(r.json()["media"], "application/yaml");
    assert_eq!(r.json()["bytes"], 5);
    assert_eq!(r.json()["keep"], 1);
    assert!(
        r.json().get("media").is_some(),
        "the answer is not filtered"
    );

    // A route of its own still filters and checks its media type.
    let mut c = Client::connect(server.local_addr());
    let r = c.request(b"GET /_native?filter_path=a HTTP/1.1\r\n\r\n");
    assert_eq!(String::from_utf8_lossy(&r.body), r#"{"a":1}"#);
    let mut c = Client::connect(server.local_addr());
    let r = c.request(&post("/_native", "application/yaml", b"a: 1\n"));
    assert_eq!(r.status, 406);
}

#[test]
fn without_a_fallback_the_same_requests_are_refused_as_before() {
    let server = start(small(), routes());
    let mut c = Client::connect(server.local_addr());
    let r = c.request(&post("/i/_doc", "application/json", b"{}"));
    assert_eq!(r.status, 400);
    assert!(
        String::from_utf8_lossy(&r.body)
            .contains("no handler found for uri [/i/_doc] and method [POST]")
    );
    let mut c = Client::connect(server.local_addr());
    let r = c.request(&post("/_native", "application/yaml", b"a: 1\n"));
    assert_eq!(r.status, 406);
}
