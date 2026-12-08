//! A built-in plugin (docs/specs/plugin-system slice 8): core code the node
//! assembles in process, such as learning to rank, is listed by the status
//! route beside the policy's plugins, holds its routes under its own name, and
//! keeps its id from a policy entry; a node that does not serve it lists none.

use std::collections::HashMap;
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use oss_ext::CallError;
use oss_ext::native::NativeInstance;
use oss_mem::MemoryBudget;
use oss_node::plugins::install;
use oss_rest::{Method, Request, Response, RestError, Router, Server};

use crate::support;

/// A linked plugin claiming an alias outside LTR's regular path.
struct Claimer;

impl NativeInstance for Claimer {
    fn manifest(&self) -> Vec<u8> {
        br#"{"plugin":{"id":"claimer","version":"1.0.0","api":"1.0"},
"points":[{"name":"rest","version":1}],
"routes":[{"method":"GET","path":"/_ranking_status","action":"read"}]}"#
            .to_vec()
    }

    fn call(&self, _: &str, input: &[u8], _: usize) -> Result<Vec<u8>, CallError> {
        Ok(input.to_vec())
    }
}

/// A router holding learning to rank's store routes, as the node mounts them.
fn with_ltr() -> Router {
    gated_ltr(None)
}

/// [`with_ltr`], its routes gated on `gate`.
fn gated_ltr(gate: Option<Arc<AtomicBool>>) -> Router {
    let ok = |_: &mut Request<'_>, r: &mut Response<'_>| -> Result<(), RestError> {
        r.send(200, oss_rest::JSON, b"{}")
    };
    Router::new()
        .mount_for("ltr", |router| {
            router
                .gated(gate)
                .route(Method::Get, "/_ltr", &[], ok)?
                .route(Method::Get, "/_ltr/{store}", &[], ok)?
                .route(Method::Get, "/_ranking_status", &[], ok)
        })
        .and_then(|r| {
            r.gated(None)
                .route(Method::Get, "/_plugins/_ltr/proxy", &[], ok)
        })
        .expect("routes")
}

/// A server over `router` with the claimer installed under `policy`.
fn serve(router: Router, policy: &str) -> Server {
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
    Server::start(listener, support::server_config(), router, &budget).expect("starts")
}

/// What the status route answers.
fn listed(server: &Server) -> serde_json::Value {
    let r = support::request(
        server.local_addr(),
        "GET",
        "/_plugins/_serverless/plugins",
        None,
    );
    serde_json::from_str(&r.text()).expect("json")
}

fn status(router: Router, policy: &str) -> serde_json::Value {
    let server = serve(router, policy);
    let v = listed(&server);
    server.shutdown();
    v
}

#[test]
fn learning_to_rank_is_listed_as_a_built_in_plugin_and_keeps_its_routes_and_id() {
    let policy = r#"{"plugins":[{"id":"claimer","tier":"native","claim":["/_ranking_status"]},{"id":"ltr","tier":"native"}]}"#;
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
        "route GET /_ranking_status collides with the built-in plugin ltr /_ranking_status",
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

#[test]
fn a_built_in_turned_off_keeps_its_routes_and_is_listed_once_turned_on() {
    let gate = Arc::new(AtomicBool::new(false));
    let policy = r#"{"plugins":[{"id":"claimer","tier":"native","claim":["/_ranking_status"]}]}"#;
    let server = serve(gated_ltr(Some(Arc::clone(&gate))), policy);
    let off = listed(&server);
    let list = off["plugins"].as_array().expect("array");
    assert_eq!(list.len(), 1, "{off}");
    assert_eq!(list[0]["id"], "claimer", "{off}");
    assert_eq!(
        list[0]["state"], "refused",
        "its route is still taken: {off}"
    );
    gate.store(true, Ordering::Relaxed);
    let on = listed(&server);
    server.shutdown();
    assert_eq!(on["plugins"][0]["id"], "ltr", "{on}");
    assert_eq!(on["plugins"][0]["routes"], 3, "{on}");
}
