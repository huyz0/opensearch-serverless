//! The request hook runs after the route is found and before the handler, and
//! the index map it sets is what `path_param("index")` and `map_index` answer.

use crate::support;

use std::borrow::Cow;
use std::sync::Arc;

use oss_rest::{
    BodyTap, IndexMap, Method, Request, RequestHook, Response, ResponseHook, RestError, Router,
};
use support::{Client, get, small, start};

#[derive(Debug)]
struct Prefix;

impl IndexMap for Prefix {
    fn map<'n>(&self, name: &'n str) -> Result<Cow<'n, str>, RestError> {
        Ok(if name == ".kibana" {
            Cow::Owned(".kibana_t".to_owned())
        } else {
            Cow::Borrowed(name)
        })
    }
}

struct Hook;

impl RequestHook for Hook {
    fn before(&self, req: &mut Request<'_>) -> Result<(), RestError> {
        if req.header("x-refuse").is_some() {
            return Err(RestError::illegal_argument("refused by the hook"));
        }
        req.set_index_map(Arc::new(Prefix));
        Ok(())
    }
}

#[test]
fn the_hook_maps_the_index_and_can_refuse_before_the_handler() {
    let router = Router::new()
        .route(
            Method::Get,
            "/{index}/_x",
            &[],
            |req: &mut Request<'_>, resp: &mut Response<'_>| {
                let mapped = req.path_param("index").expect("index").into_owned();
                let body = req.map_index(".kibana").expect("map").into_owned();
                resp.send(
                    200,
                    "text/plain; charset=UTF-8",
                    format!("{mapped} {body}").as_bytes(),
                )
            },
        )
        .expect("route")
        .with_request_hook(Arc::new(Hook));
    let server = start(small(), router);
    let mut client = Client::connect(server.local_addr());
    let reply = client.request(&get("/.kibana/_x"));
    assert_eq!(reply.status, 200);
    assert_eq!(reply.body, b".kibana_t .kibana_t");
    let reply = client.request(&get("/other/_x"));
    assert_eq!(reply.body, b"other .kibana_t");
    let raw = b"GET /.kibana/_x HTTP/1.1\r\nHost: t\r\nx-refuse: 1\r\n\r\n";
    let mut client = Client::connect(server.local_addr());
    assert_eq!(client.request(raw).status, 400);
    server.shutdown();
}

struct Seen(std::sync::Mutex<Vec<(String, u16)>>);

impl ResponseHook for Seen {
    fn after(&self, req: &Request<'_>, status: u16) {
        self.0
            .lock()
            .expect("lock")
            .push((req.raw_path().to_owned(), status));
    }
}

// docs/specs/security-parity AC-88
#[test]
fn the_response_hook_sees_each_handled_request_and_its_status() {
    let seen = Arc::new(Seen(std::sync::Mutex::new(Vec::new())));
    let router = Router::new()
        .route(
            Method::Get,
            "/{index}/_x",
            &[],
            |req: &mut Request<'_>, resp: &mut Response<'_>| {
                let status = if req.path_param("index").as_deref() == Some("bad") {
                    404
                } else {
                    200
                };
                resp.send(status, "text/plain; charset=UTF-8", b"x")
            },
        )
        .expect("route")
        .route(
            Method::Get,
            "/{index}/_err",
            &[],
            |_: &mut Request<'_>, _: &mut Response<'_>| Err(RestError::illegal_argument("no")),
        )
        .expect("route")
        .with_response_hook(Arc::clone(&seen) as Arc<dyn ResponseHook>);
    let server = start(small(), router);
    let mut client = Client::connect(server.local_addr());
    assert_eq!(client.request(&get("/a/_x")).status, 200);
    assert_eq!(client.request(&get("/bad/_x")).status, 404);
    assert_eq!(client.request(&get("/a/_err")).status, 400);
    assert_eq!(client.request(&get("/nothing")).status, 400);
    server.shutdown();
    let seen = seen.0.lock().expect("lock").clone();
    assert_eq!(
        seen,
        vec![("/a/_x".to_owned(), 200), ("/bad/_x".to_owned(), 404)],
        "a handler error and an unrouted path are not handled answers"
    );
}

type Bytes = Arc<std::sync::Mutex<(Vec<u8>, usize)>>;

struct Tapping(Bytes);

struct Tap(Bytes);

impl BodyTap for Tap {
    fn feed(&mut self, data: &[u8]) {
        self.0.lock().expect("lock").0.extend_from_slice(data);
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        let mut held = self.0.lock().expect("lock");
        held.1 = held.1.saturating_add(1);
    }
}

impl ResponseHook for Tapping {
    fn after(&self, _: &Request<'_>, _: u16) {}

    fn tap(&self, req: &Request<'_>) -> Option<Box<dyn BodyTap>> {
        (!req.raw_path().starts_with("/skip"))
            .then(|| Box::new(Tap(Arc::clone(&self.0))) as Box<dyn BodyTap>)
    }
}

// docs/specs/security-parity AC-90
#[test]
fn the_tap_sees_the_body_before_filter_path_cuts_it() {
    let bytes: Bytes = Arc::default();
    let router = Router::new()
        .route(
            Method::Get,
            "/{index}/_x",
            &[],
            |_: &mut Request<'_>, resp: &mut Response<'_>| {
                resp.send(
                    200,
                    "application/json; charset=UTF-8",
                    br#"{"a":1,"hits":{"_source":{"b":2}}}"#,
                )
            },
        )
        .expect("route")
        .with_response_hook(Arc::new(Tapping(Arc::clone(&bytes))) as Arc<dyn ResponseHook>);
    let server = start(small(), router);
    let mut client = Client::connect(server.local_addr());
    let reply = client.request(&get("/a/_x?filter_path=a"));
    assert_eq!(reply.status, 200);
    assert_eq!(reply.body, br#"{"a":1}"#);
    let reply = client.request(&get("/skip/_x"));
    assert_eq!(reply.status, 200);
    server.shutdown();
    let (seen, dropped) = bytes.lock().expect("lock").clone();
    assert_eq!(seen, br#"{"a":1,"hits":{"_source":{"b":2}}}"#);
    assert_eq!(dropped, 1, "one tap, ended with its response");
}

#[derive(Debug)]
struct OnlyOurs;

impl oss_rest::ItemPlace for OnlyOurs {
    fn place(&self, name: &str) -> Result<(), (u16, oss_rest::Exception)> {
        if name.starts_with("ours") {
            Ok(())
        } else {
            Err((
                400,
                oss_rest::Exception::new("illegal_argument_exception", "not ours"),
            ))
        }
    }
}

#[test]
fn the_item_place_reaches_every_routed_handler_and_its_readers() {
    let place = |req: &mut Request<'_>, resp: &mut Response<'_>| {
        let ours = req.place_item("ours_x").is_ok();
        let theirs = req.place_item("theirs_x").map_err(|(s, _)| s);
        let carried = req.item_place().is_some_and(|p| p.place("ours_y").is_ok());
        resp.send(
            200,
            "text/plain; charset=UTF-8",
            format!("{ours} {theirs:?} {carried}").as_bytes(),
        )
    };
    let router = Router::new()
        .route(Method::Get, "/_x", &[], place)
        .expect("route")
        .with_item_place(Arc::new(OnlyOurs));
    let server = start(small(), router);
    let mut client = Client::connect(server.local_addr());
    let reply = client.request(&get("/_x"));
    assert_eq!(reply.status, 200);
    assert_eq!(reply.body, b"true Err(400) true");

    // Without one, every name is served.
    let router = Router::new()
        .route(Method::Get, "/_x", &[], place)
        .expect("route");
    let server = start(small(), router);
    let mut client = Client::connect(server.local_addr());
    let reply = client.request(&get("/_x"));
    assert_eq!(reply.body, b"true Ok(()) false");
}
