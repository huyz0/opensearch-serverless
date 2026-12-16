//! docs/specs/request-tracing, AC-10: `GET /_trace/{id}` answers with the
//! spans this node holds for a trace.

#![cfg(all(feature = "reader", feature = "writer"))]

#[path = "support/mod.rs"]
mod support;

use std::net::TcpListener;

use oss_mem::MemoryBudget;
use oss_obs::{config, context, ring, span};
use oss_rest::{Router, Server};

const TRACE: &str = "5bf92f3577b34da6a3ce929d0e0e4736";

fn server() -> Server {
    let router = oss_node::usage_metrics::trace_route::routes(Router::new()).expect("route");
    Server::start(
        TcpListener::bind("127.0.0.1:0").expect("binds"),
        support::server_config(),
        router,
        &MemoryBudget::new(&support::budget_config()),
    )
    .expect("starts")
}

#[test]
fn the_route_returns_the_spans_held_for_a_trace_and_refuses_the_rest() {
    config::set_enabled(true);
    config::set_ring_spans(1_000);
    ring::clear();
    {
        let _ctx = context::scope_from_headers(
            Some(&format!("00-{TRACE}-00f067aa0ba902b7-01")),
            None,
            None,
        );
        let _root = span::root("rest.request", "GET", span::Kind::Server);
        let mut call = span::child(
            "transport.call",
            "indices:data/read/search[s]",
            span::Kind::Client,
        );
        call.attr("bytes", 42);
        call.failed();
    }
    let server = server();
    let addr = server.local_addr();

    let found = support::request(addr, "GET", &format!("/_trace/{TRACE}"), None);
    assert_eq!(found.status, 200, "{}", found.text());
    let body: serde_json::Value = serde_json::from_str(&found.text()).expect("json");
    assert_eq!(body["trace_id"], TRACE);
    let spans = body["spans"].as_array().expect("spans");
    assert_eq!(spans.len(), 2);
    let call = spans
        .iter()
        .find(|s| s["name"] == "transport.call")
        .expect("call");
    assert_eq!(call["kind"], "client");
    assert_eq!(call["detail"], "indices:data/read/search[s]");
    assert_eq!(call["error"], true);
    assert_eq!(call["attrs"]["bytes"], 42);
    let root = spans
        .iter()
        .find(|s| s["name"] == "rest.request")
        .expect("root");
    assert_eq!(root["parent_id"], "00f067aa0ba902b7");
    assert_eq!(call["parent_id"], root["span_id"]);

    let missing = support::request(
        addr,
        "GET",
        &format!("/_trace/{}", "0".repeat(31) + "1"),
        None,
    );
    assert_eq!(missing.status, 404);
    let bad = support::request(addr, "GET", "/_trace/not-a-trace", None);
    assert_eq!(bad.status, 400);
    let upper = support::request(
        addr,
        "GET",
        &format!("/_trace/{}", TRACE.to_uppercase()),
        None,
    );
    assert_eq!(upper.status, 400, "a trace id is lowercase hex");
    server.shutdown();
}
