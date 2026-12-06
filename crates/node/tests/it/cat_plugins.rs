//! `GET /_cat/plugins`: one row for each built-in plugin the answering node
//! serves now, named as the stock plugin.

use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use oss_mem::MemoryBudget;
use oss_node::info_route::STOCK_VERSION;
use oss_node::plugins::cat_routes;
use oss_rest::{Method, Request, Response, RestError, Router, Server};

use crate::support;

/// A router holding k-NN's routes behind `knn` and learning to rank's.
fn router(knn: Arc<AtomicBool>) -> Router {
    let ok = |_: &mut Request<'_>, r: &mut Response<'_>| -> Result<(), RestError> {
        r.send(200, oss_rest::JSON, b"{}")
    };
    Router::new()
        .gated(Some(knn))
        .mount_for("knn", |r| {
            r.route(Method::Get, "/_plugins/_knn/stats", &[], ok)
        })
        .map(|r| r.gated(None))
        .and_then(|r| r.mount_for("ltr", |r| r.route(Method::Get, "/_ranking_status", &[], ok)))
        .and_then(|r| r.prefix("/_plugins/_sql", ok))
        .and_then(|r| r.route(Method::Get, "/_search", &[], ok))
        .expect("routes")
}

fn serve(router: Router, local: &str) -> Server {
    let router = cat_routes(router, local).expect("mounts");
    let budget = MemoryBudget::new(&support::budget_config());
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    Server::start(listener, support::server_config(), router, &budget).expect("starts")
}

fn get(server: &Server, target: &str) -> (u16, String) {
    let r = support::request(server.local_addr(), "GET", target, None);
    (r.status, r.text())
}

#[test]
fn each_served_built_in_is_a_row_named_as_the_stock_plugin_on_the_answering_node() {
    let server = serve(router(Arc::new(AtomicBool::new(true))), "node-0");
    let version = format!("{STOCK_VERSION}.0");
    let (status, text) = get(&server, "/_cat/plugins?v");
    assert_eq!(status, 200, "{text}");
    assert_eq!(
        text,
        format!(
            "name   component      version\nnode-0 opensearch-knn {version}\nnode-0 opensearch-ltr {version}\n"
        )
    );
    let (_, text) = get(&server, "/_cat/plugins?h=id,c,d&s=c:desc");
    assert_eq!(
        text,
        "node-0 opensearch-ltr opensearch-ltr (built in)\nnode-0 opensearch-knn opensearch-knn (built in)\n"
    );
    let (_, text) = get(&server, "/_cat/plugins?format=json&h=name,component");
    let v: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!(
        v,
        serde_json::json!([
            {"name": "node-0", "component": "opensearch-knn"},
            {"name": "node-0", "component": "opensearch-ltr"},
        ])
    );
    let (status, text) = get(&server, "/_cat/plugins?s=nope");
    assert_eq!(status, 400, "{text}");
    server.shutdown();
}

#[test]
fn a_built_in_switched_off_is_not_listed_until_switched_on() {
    let knn = Arc::new(AtomicBool::new(false));
    let server = serve(router(Arc::clone(&knn)), "node-0");
    assert_eq!(get(&server, "/_cat/plugins?h=c").1, "opensearch-ltr\n");
    knn.store(true, Ordering::Relaxed);
    assert_eq!(
        get(&server, "/_cat/plugins?h=c").1,
        "opensearch-knn\nopensearch-ltr\n"
    );
    server.shutdown();
}

#[test]
fn a_node_serving_no_built_in_lists_no_row() {
    let server = serve(Router::new(), "node-9");
    assert_eq!(get(&server, "/_cat/plugins").1, "");
    server.shutdown();
}
