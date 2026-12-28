//! A call into a running server's own routes with no socket: the same router,
//! route checks and handlers, an internal caller and no guard.

use crate::support;

use oss_rest::{
    Authorization, Authorizer, Denial, Guard, JSON, Method, Request, Response, RestError, Router,
    Verdict,
};
use serde_json::{Value, json};
use support::{small, start};

fn echo(req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
    let mut body = Vec::new();
    while let Some(c) = req.body().next_chunk()? {
        body.extend_from_slice(c);
    }
    let out = json!({
        "bytes": body.len(),
        "name": req.path_param("name").map(|n| n.into_owned()),
        "flag": req.param("flag").map(|n| n.into_owned()),
        "principal": req.principal().map(str::to_owned),
        "text": String::from_utf8_lossy(&body),
    });
    resp.send(200, JSON, out.to_string().as_bytes())
}

const OPEN: &[(Method, &str)] = &[
    (Method::Post, "/x/{name}"),
    (Method::Get, "/boom"),
    (Method::Get, "/refuse"),
];

fn router() -> Router {
    Router::new()
        .route(Method::Post, "/x/{name}", &["flag"], echo)
        .and_then(|r| {
            r.route(
                Method::Get,
                "/boom",
                &[],
                |_: &mut Request<'_>, _: &mut Response<'_>| panic!("boom"),
            )
        })
        .and_then(|r| {
            r.route(
                Method::Get,
                "/refuse",
                &[],
                |_: &mut Request<'_>, _: &mut Response<'_>| Err(RestError::illegal_argument("no")),
            )
        })
        .expect("routes")
}

fn parsed(body: &[u8]) -> Value {
    serde_json::from_slice(body).expect("json")
}

#[test]
fn a_local_call_runs_the_route_with_its_path_query_and_body() {
    let server = start(small(), router());
    let local = server.local(OPEN);
    let reply = local
        .call(
            Method::Post,
            "/x/logs?flag=true",
            Some("application/json"),
            br#"{"a":1}"#,
        )
        .expect("reply");
    assert_eq!(reply.status, 200);
    let v = parsed(&reply.body);
    assert_eq!(v["name"], "logs");
    assert_eq!(v["flag"], "true");
    assert_eq!(v["bytes"], 7);
    assert_eq!(v["text"], r#"{"a":1}"#);
    assert_eq!(v["principal"], "internal");
    server.shutdown();
}

#[test]
fn a_local_head_can_omit_the_representation_length() {
    let router = Router::new()
        .route(
            Method::Head,
            "/exists",
            &[],
            |_: &mut Request<'_>, resp: &mut Response<'_>| resp.send_head(200, JSON),
        )
        .expect("HEAD route");
    let server = start(small(), router);
    let reply = server
        .local(&[(Method::Head, "/exists")])
        .call(Method::Head, "/exists", None, b"")
        .expect("reply");
    assert_eq!(reply.status, 200);
    assert!(reply.body.is_empty());
    server.shutdown();
}

#[test]
fn a_local_call_is_refused_as_a_request_is() {
    let server = start(small(), router());
    let local = server.local(OPEN);
    let status = |m: Method, t: &str| {
        local
            .call(m, t, Some("application/json"), b"")
            .map(|r| r.status)
    };
    assert_eq!(status(Method::Get, "/nope").unwrap_err().status(), 400);
    assert_eq!(status(Method::Get, "/x/a").unwrap_err().status(), 405);
    assert_eq!(
        status(Method::Post, "/x/a?bogus=1").unwrap_err().status(),
        400
    );
    assert_eq!(
        status(Method::Get, "/refuse").unwrap(),
        400,
        "a handler's refusal is its reply"
    );
    assert_eq!(
        status(Method::Get, "/boom").unwrap(),
        500,
        "a panic is a 500, not a crash"
    );
    // an unsupported media type is refused as it is on the wire
    let bogus = local
        .call(Method::Post, "/x/a", Some("text/plain"), b"{}")
        .unwrap_err();
    assert_eq!(bogus.status(), 406);
    // a head cannot be injected through the target or the content type
    for (t, ct) in [
        ("/x/a\r\nx-opaque-id: z", "application/json"),
        ("/x/a b", "application/json"),
        ("/x/a", "application/json\r\nx: y"),
    ] {
        assert_eq!(
            local
                .call(Method::Post, t, Some(ct), b"{}")
                .unwrap_err()
                .status(),
            400
        );
    }
    // a body without a content type is refused as it is on the wire
    let none = local.call(Method::Post, "/x/a", None, b"{}").unwrap_err();
    assert_eq!(none.status(), 406);
    server.shutdown();
}

#[test]
fn a_local_body_over_the_limit_is_refused_before_the_handler_runs() {
    let config = oss_rest::ServerConfig {
        max_content_length: 1000,
        ..small()
    };
    let server = start(config, router());
    let local = server.local(OPEN);
    let at = local.call(
        Method::Post,
        "/x/a",
        Some("application/json"),
        &[b'a'; 1000],
    );
    assert_eq!(at.map(|r| r.status).ok(), Some(200));
    let over = local.call(
        Method::Post,
        "/x/a",
        Some("application/json"),
        &[b'a'; 1001],
    );
    assert_eq!(over.err().map(|e| e.status()), Some(413));
    server.shutdown();
}

fn denial(status: u16) -> Denial {
    Denial {
        status,
        content_type: JSON,
        body: "{}".to_owned(),
        challenge: None,
    }
}

struct Closed;
impl Guard for Closed {
    fn admit(&self, _: &oss_rest::Admission<'_>) -> Verdict {
        Verdict::Deny(denial(401))
    }
}
struct Never;
impl Authorizer for Never {
    fn authorize(&self, _: &Authorization<'_>) -> Option<Denial> {
        Some(denial(403))
    }
}

#[test]
fn a_local_call_is_internal_and_passes_neither_guard_nor_authorizer() {
    let secured = router()
        .with_guard(std::sync::Arc::new(Closed))
        .with_authorizer(std::sync::Arc::new(Never));
    let server = start(small(), secured);
    let reply = server
        .local(OPEN)
        .call(Method::Post, "/x/a", Some("application/json"), b"{}")
        .expect("reply");
    assert_eq!(reply.status, 200);
    server.shutdown();
}

#[test]
fn a_route_off_the_allowlist_is_refused_before_its_handler_runs() {
    let server = start(small(), router());
    let local = server.local(&[(Method::Get, "/refuse")]);
    let err = local
        .call(Method::Post, "/x/a", Some("application/json"), b"{}")
        .unwrap_err();
    assert_eq!(err.status(), 403);
    assert_eq!(
        local
            .call(Method::Get, "/refuse", None, b"")
            .unwrap()
            .status,
        400
    );
    server.shutdown();
}
