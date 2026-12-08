//! The request hook runs after the route is found and before the handler, and
//! the index map it sets is what `path_param("index")` and `map_index` answer.

mod support;

use std::borrow::Cow;
use std::sync::Arc;

use oss_rest::{IndexMap, Method, Request, RequestHook, Response, ResponseHook, RestError, Router};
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
