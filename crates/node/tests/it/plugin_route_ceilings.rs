//! A route's declared ceilings (docs/specs/plugin-route-ceilings AC-3, AC-4):
//! the route's own `max_in` bounds its request body and its `max_out` bounds
//! what the plugin may answer; a route that declares nothing keeps the point's.

use std::collections::HashMap;
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use oss_ext::CallError;
use oss_ext::native::NativeInstance;
use oss_ext::rest::{RestRequest, RestResponse};
use oss_mem::MemoryBudget;
use oss_node::plugins::{Policy, Registry, mount};
use oss_rest::{Router, Server};

use crate::support;

const MANIFEST: &str = r#"{"plugin":{"id":"small","version":"1.0.0","api":"1.0"},
"points":[{"name":"rest","version":1}],
"routes":[
{"method":"POST","path":"/_plugins/small/tight","action":"small","max_in":16,"max_out":256},
{"method":"POST","path":"/_plugins/small/open","action":"small"}]}"#;

/// Answers a body as long as the request body says: `<n>` bytes of `a`.
struct Small {
    calls: AtomicUsize,
}

impl NativeInstance for Small {
    fn manifest(&self) -> Vec<u8> {
        MANIFEST.as_bytes().to_vec()
    }

    fn call(&self, _point: &str, input: &[u8], max: usize) -> Result<Vec<u8>, CallError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let req = RestRequest::decode(input, 1 << 20).expect("a valid request");
        let n: usize = String::from_utf8_lossy(&req.body)
            .trim()
            .parse()
            .unwrap_or(0);
        let out = RestResponse {
            status: 200,
            headers: Vec::new(),
            body: vec![b'a'; n],
        }
        .encode();
        // The host's ceiling is what the route declared.
        assert!(max == 256 || max == (4 << 20), "ceiling {max}");
        Ok(out)
    }
}

fn node() -> (Server, Arc<Small>) {
    let plugin = Arc::new(Small {
        calls: AtomicUsize::new(0),
    });
    let linked: HashMap<String, Arc<dyn NativeInstance>> = HashMap::from([(
        "small".to_owned(),
        plugin.clone() as Arc<dyn NativeInstance>,
    )]);
    let policy = Policy::parse(r#"{"plugins":[{"id":"small","tier":"native"}]}"#).expect("policy");
    let registry = Registry::load(&policy, &linked, &[]);
    let router = mount(Router::new(), &registry, || 0).expect("mounts");
    let budget = MemoryBudget::new(&support::budget_config());
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    (server, plugin)
}

#[test]
fn a_body_over_the_routes_max_in_is_a_413_before_the_plugin_is_called() {
    let (server, plugin) = node();
    let at = support::request(
        server.local_addr(),
        "POST",
        "/_plugins/small/tight",
        Some(b"8               "),
    );
    assert_eq!(at.status, 200, "{}", at.text());
    let calls = plugin.calls.load(Ordering::SeqCst);
    let over = support::request(
        server.local_addr(),
        "POST",
        "/_plugins/small/tight",
        Some(b"8                "),
    );
    assert_eq!(over.status, 413, "{}", over.text());
    assert_eq!(plugin.calls.load(Ordering::SeqCst), calls, "not called");
    server.shutdown();
}

#[test]
fn an_answer_over_the_routes_max_out_is_refused_and_a_small_one_served() {
    let (server, _) = node();
    let ok = support::request(
        server.local_addr(),
        "POST",
        "/_plugins/small/tight",
        Some(b"10"),
    );
    assert_eq!(ok.status, 200, "{}", ok.text());
    let mut body = b"1000".to_vec();
    body.resize(16, b' ');
    let big = support::request(
        server.local_addr(),
        "POST",
        "/_plugins/small/tight",
        Some(&body),
    );
    assert!(big.status >= 400, "{} {}", big.status, big.text());
    server.shutdown();
}

#[test]
fn a_route_that_declares_nothing_keeps_the_points_ceilings() {
    let (server, _) = node();
    let mut body = b"100000".to_vec();
    body.resize(1000, b' ');
    let r = support::request(
        server.local_addr(),
        "POST",
        "/_plugins/small/open",
        Some(&body),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.text().len(), 100_000);
    server.shutdown();
}
