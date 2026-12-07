//! The request hook runs after the route is found and before the handler, and
//! the index map it sets is what `path_param("index")` and `map_index` answer.

mod support;

use std::borrow::Cow;
use std::sync::Arc;

use oss_rest::{IndexMap, Method, Request, RequestHook, Response, RestError, Router};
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
