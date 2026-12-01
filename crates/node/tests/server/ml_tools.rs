//! docs/specs/ml-commons slice 4: the tool list, read from memory, as stock 3.10 answers it.

use crate::support;

use std::net::TcpListener;
use std::sync::Arc;

use oss_blob::{BlobStore, Emulator};
use oss_mem::MemoryBudget;
use oss_node::ml_route::{MlService, routes};
use oss_rest::{Router, Server};
use serde_json::Value;

/// The recording of the stock plugin, whose steps 69 and 70 are the tool routes.
const STOCK: &str = include_str!("../../../../fixtures/stock-plugins/ml.json");

fn start() -> (Server, Arc<Emulator>) {
    let store = Arc::new(Emulator::new(1 << 28, 5));
    let blobs = Arc::clone(&store) as Arc<dyn BlobStore>;
    let service = Arc::new(MlService::new(&blobs, "", 1 << 16));
    let router = routes(Router::new(), &service).expect("routes");
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let budget = MemoryBudget::new(&support::budget_config());
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    (server, store)
}

fn recorded(path: &str) -> Value {
    let all: Value = serde_json::from_str(STOCK).unwrap();
    let steps = all["steps"].as_array().unwrap();
    let step = steps
        .iter()
        .find(|s| s["request"]["path"] == path)
        .unwrap_or_else(|| panic!("no step for {path}"));
    step["response"]["body"].clone()
}

fn get(server: &Server, path: &str) -> support::Reply {
    support::request(
        server.local_addr(),
        "GET",
        &format!("/_plugins/_ml{path}"),
        None,
    )
}

#[test]
fn the_tool_list_and_a_tool_are_what_stock_answers_and_cost_no_request() {
    let (server, store) = start();
    let list = get(&server, "/tools");
    assert_eq!(list.status, 200, "{}", list.text());
    let got: Value = serde_json::from_str(&list.text()).unwrap();
    assert_eq!(got, recorded("/_plugins/_ml/tools"));
    let one = get(&server, "/tools/MLModelTool");
    assert_eq!(one.status, 200, "{}", one.text());
    let got: Value = serde_json::from_str(&one.text()).unwrap();
    assert_eq!(got, recorded("/_plugins/_ml/tools/MLModelTool"));
    assert_eq!(store.meter().total(), 0, "tools are read from memory");
}

#[test]
fn an_unknown_tool_is_404() {
    let (server, _) = start();
    let reply = get(&server, "/tools/NoSuchTool");
    assert_eq!(reply.status, 404, "{}", reply.text());
    assert!(reply.text().contains("NoSuchTool"), "{}", reply.text());
}
