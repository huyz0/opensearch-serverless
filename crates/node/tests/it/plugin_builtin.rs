//! A built-in plugin (docs/specs/plugin-system slice 8): core code the node
//! assembles in process, such as learning to rank, is listed by the status
//! route beside the policy's plugins, holds its routes under its own name, and
//! keeps its id from a policy entry; a node that does not serve it lists none.

use std::collections::HashMap;
use std::net::TcpListener;
use std::sync::Arc;

use oss_ext::CallError;
use oss_ext::native::NativeInstance;
use oss_mem::MemoryBudget;
use oss_node::plugins::install;
use oss_rest::{Method, Request, Response, RestError, Router, Server};

use crate::support;

/// A linked plugin claiming `/_ltr/{name}` as its route.
struct Claimer;

impl NativeInstance for Claimer {
    fn manifest(&self) -> Vec<u8> {
        br#"{"plugin":{"id":"claimer","version":"1.0.0","api":"1.0"},
"points":[{"name":"rest","version":1}],
"routes":[{"method":"GET","path":"/_ltr/{name}","action":"read"}]}"#
            .to_vec()
    }

    fn call(&self, _: &str, input: &[u8], _: usize) -> Result<Vec<u8>, CallError> {
        Ok(input.to_vec())
    }
}

/// A router holding learning to rank's store routes, as the node mounts them.
fn with_ltr() -> Router {
    let ok = |_: &mut Request<'_>, r: &mut Response<'_>| -> Result<(), RestError> {
        r.send(200, oss_rest::JSON, b"{}")
    };
    Router::new()
        .route(Method::Get, "/_ltr", &[], ok)
        .and_then(|r| r.route(Method::Get, "/_ltr/{store}", &[], ok))
        .and_then(|r| r.route(Method::Get, "/_plugins/_ltr/_stats", &[], ok))
        .expect("routes")
}

fn status(router: Router, policy: &str) -> serde_json::Value {
    let linked: HashMap<String, Arc<dyn NativeInstance>> = HashMap::from([(
        "claimer".to_owned(),
        Arc::new(Claimer) as Arc<dyn NativeInstance>,
    )]);
    let router = install(
        router,
        policy,
        &linked,
        &(Arc::new(oss_ext::host::NoBackend) as Arc<dyn oss_ext::host::Backend>),
        || 0,
        &oss_node::lifecycle_bus::Bus::default(),
    )
    .expect("installs");
    let budget = MemoryBudget::new(&support::budget_config());
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    let r = support::request(
        server.local_addr(),
        "GET",
        "/_plugins/_serverless/plugins",
        None,
    );
    server.shutdown();
    serde_json::from_str(&r.text()).expect("json")
}

#[test]
fn learning_to_rank_is_listed_as_a_built_in_plugin_and_keeps_its_routes_and_id() {
    let policy = r#"{"plugins":[{"id":"claimer","tier":"native","claim":["/_ltr"]},{"id":"ltr","tier":"native"}]}"#;
    let v = status(with_ltr(), policy);
    let list = v["plugins"].as_array().expect("array");
    assert_eq!(list.len(), 3, "{v}");
    assert_eq!(list[0]["id"], "ltr", "{v}");
    assert_eq!(list[0]["tier"], "builtin", "{v}");
    assert_eq!(list[0]["state"], "ready", "{v}");
    assert_eq!(list[0]["routes"], 3, "{v}");
    assert_eq!(list[1]["id"], "claimer");
    assert_eq!(list[1]["state"], "refused");
    assert_eq!(
        list[1]["reason"],
        "route GET /_ltr/{name} collides with the built-in plugin ltr /_ltr/{store}",
        "{v}"
    );
    assert_eq!(list[2]["id"], "ltr");
    assert_eq!(list[2]["state"], "refused");
    assert_eq!(
        list[2]["reason"], "`ltr` is the id of a built-in plugin",
        "{v}"
    );
}

#[test]
fn a_node_that_does_not_serve_learning_to_rank_lists_no_built_in_plugin() {
    let v = status(Router::new(), "");
    assert_eq!(v, serde_json::json!({"plugins": []}));
}
