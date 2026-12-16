//! A linked-in plugin served over HTTP (docs/specs/plugin-system AC-5, AC-7,
//! AC-10): its routes mount, a request reaches it with no credentials, its
//! answer is validated, and a plugin that fails is answered and fenced.

use std::collections::HashMap;
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use oss_ext::CallError;
use oss_ext::native::NativeInstance;
use oss_ext::rest::{RestRequest, RestResponse};
use oss_mem::MemoryBudget;
use oss_node::plugins::{InstallError, Policy, Registry, install, mount};
use oss_rest::{Router, Server};

use crate::support;

const MANIFEST: &str = r#"{"plugin":{"id":"echo","version":"1.0.0","api":"1.0"},
"points":[{"name":"rest","version":1}],
"routes":[
{"method":"POST","path":"/_plugins/echo/{word}","action":"echo","query":["size"]},
{"method":"GET","path":"/_plugins/echo/{word}","action":"echo","query":["size"]}]}"#;

/// Echoes the call back as JSON; `panic` panics, `garbage` answers bytes that
/// are not a response, `big` answers a response over the ceiling's reach.
struct Echo {
    calls: AtomicUsize,
}

impl NativeInstance for Echo {
    fn manifest(&self) -> Vec<u8> {
        MANIFEST.as_bytes().to_vec()
    }

    fn call(&self, _point: &str, input: &[u8], _max: usize) -> Result<Vec<u8>, CallError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let req = RestRequest::decode(input, 1 << 20).expect("the host sends a valid request");
        match req.body.as_slice() {
            b"panic" => panic!("boom"),
            b"garbage" => return Ok(vec![9, 9, 9]),
            _ => {}
        }
        let text = |pairs: &[(String, String)]| {
            pairs
                .iter()
                .map(|(a, b)| format!("{a}={b}"))
                .collect::<Vec<_>>()
                .join(",")
        };
        let body = format!(
            "word:{};query:{};headers:{};body:{}",
            text(&req.path_params),
            text(&req.query),
            text(&req.headers),
            String::from_utf8_lossy(&req.body)
        );
        Ok(RestResponse {
            status: 201,
            headers: vec![
                ("x-plugin".into(), "yes".into()),
                ("content-type".into(), "text/plain".into()),
                ("set-cookie".into(), "a=b".into()),
            ],
            body: body.into_bytes(),
        }
        .encode())
    }
}

fn node() -> (Server, Arc<Echo>) {
    node_guard(None)
}

fn node_guard(guard: Option<Arc<dyn oss_rest::Guard>>) -> (Server, Arc<Echo>) {
    let echo = Arc::new(Echo {
        calls: AtomicUsize::new(0),
    });
    let linked: HashMap<String, Arc<dyn NativeInstance>> =
        HashMap::from([("echo".to_owned(), echo.clone() as Arc<dyn NativeInstance>)]);
    let policy = Policy::parse(r#"{"plugins":[{"id":"echo","tier":"native"}]}"#).expect("policy");
    let registry = Registry::load(&policy, &linked, &[]);
    let router = mount(Router::new(), &registry, || 0).expect("mounts");
    let router = match guard {
        Some(guard) => router.with_guard(guard),
        None => router,
    };
    let budget = MemoryBudget::new(&support::budget_config());
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    (server, echo)
}

#[test]
fn a_request_reaches_the_plugin_without_credentials_and_its_answer_is_sent() {
    let (server, _) = node();
    let r = support::request_as(
        server.local_addr(),
        "POST",
        "/_plugins/echo/oslo?size=3",
        Some(b"hi"),
        Some("raw:Bearer secret"),
    );
    assert_eq!(r.status, 201, "{}", r.text());
    assert_eq!(
        r.text(),
        "word:word=oslo;query:size=3;headers:content-type=application/json;body:hi"
    );
    assert_eq!(r.header("x-plugin"), Some("yes"));
    assert_eq!(r.header("content-type"), Some("text/plain"));
    assert_eq!(r.header("set-cookie"), None, "a plugin cannot set a cookie");
    server.shutdown();
}

// docs/specs/plugin-rest-context-refusals AC-2
#[test]
fn a_selected_tenant_is_refused_before_a_plugin_body_is_read() {
    let (server, echo) = node();
    let over_ceiling = vec![b'x'; (1 << 20) + 1];
    for headers in [
        vec![("securitytenant", "global")],
        vec![("SecurityTenant", "")],
        vec![("securitytenant", "global"), ("SECURITYTENANT", "other")],
    ] {
        let reply = support::request_with(
            server.local_addr(),
            "POST",
            "/_plugins/echo/x",
            Some(&over_ceiling),
            None,
            &headers,
        );
        assert_eq!(reply.status, 501, "{}", reply.text());
        let error: serde_json::Value = serde_json::from_slice(&reply.body).expect("typed error");
        assert_eq!(error["error"]["type"], "unsupported_operation_exception");
        assert_eq!(echo.calls.load(Ordering::SeqCst), 0);
    }
    let ordinary = support::request(server.local_addr(), "POST", "/_plugins/echo/x", Some(b"hi"));
    assert_eq!(ordinary.status, 201, "{}", ordinary.text());
    assert_eq!(echo.calls.load(Ordering::SeqCst), 1);
    server.shutdown();
}

// docs/specs/plugin-rest-context-refusals AC-4
#[test]
fn a_token_with_empty_backend_roles_is_also_refused_before_the_sdk() {
    struct Token;
    impl oss_rest::Guard for Token {
        fn admit(&self, _: &oss_rest::Admission<'_>) -> oss_rest::Verdict {
            oss_rest::Verdict::Allow(Some(oss_rest::Identity::token("external".into(), vec![])))
        }
    }
    let (server, echo) = node_guard(Some(Arc::new(Token)));
    let reply = support::request(server.local_addr(), "POST", "/_plugins/echo/x", Some(b"hi"));
    assert_eq!(reply.status, 501, "{}", reply.text());
    let error: serde_json::Value = serde_json::from_slice(&reply.body).expect("typed refusal");
    assert_eq!(error["error"]["type"], "unsupported_operation_exception");
    assert_eq!(echo.calls.load(Ordering::SeqCst), 0);
    server.shutdown();
}

#[test]
fn a_query_parameter_the_manifest_does_not_name_is_refused_by_the_router() {
    let (server, echo) = node();
    let r = support::request(server.local_addr(), "GET", "/_plugins/echo/x?other=1", None);
    assert_eq!(r.status, 400, "{}", r.text());
    assert_eq!(echo.calls.load(Ordering::SeqCst), 0);
    server.shutdown();
}

#[test]
fn a_panic_answers_500_and_the_next_request_is_served() {
    let (server, _) = node();
    let r = support::request(
        server.local_addr(),
        "POST",
        "/_plugins/echo/x",
        Some(b"panic"),
    );
    assert_eq!(r.status, 500, "{}", r.text());
    assert!(r.text().contains("plugin_failed"), "{}", r.text());
    let r = support::request(server.local_addr(), "POST", "/_plugins/echo/x", Some(b"ok"));
    assert_eq!(r.status, 201, "{}", r.text());
    server.shutdown();
}

#[test]
fn a_malformed_answer_is_a_502_and_never_reaches_the_client() {
    let (server, _) = node();
    let r = support::request(
        server.local_addr(),
        "POST",
        "/_plugins/echo/x",
        Some(b"garbage"),
    );
    assert_eq!(r.status, 502, "{}", r.text());
    assert!(r.text().contains("plugin_malformed"), "{}", r.text());
    server.shutdown();
}

#[test]
fn five_failures_open_the_breaker_and_the_plugin_is_not_called_again() {
    let (server, echo) = node();
    for _ in 0..5 {
        let r = support::request(
            server.local_addr(),
            "POST",
            "/_plugins/echo/x",
            Some(b"panic"),
        );
        assert_eq!(r.status, 500);
    }
    let before = echo.calls.load(Ordering::SeqCst);
    let r = support::request(server.local_addr(), "POST", "/_plugins/echo/x", Some(b"ok"));
    assert_eq!(r.status, 503, "{}", r.text());
    assert!(r.text().contains("plugin_unavailable"), "{}", r.text());
    assert_eq!(
        echo.calls.load(Ordering::SeqCst),
        before,
        "no call was made"
    );
    server.shutdown();
}

#[test]
fn a_body_over_the_points_ceiling_is_a_413_before_the_plugin_is_called() {
    let (server, echo) = node();
    let body = vec![b'a'; (1 << 20) + 1];
    let r = support::request(server.local_addr(), "POST", "/_plugins/echo/x", Some(&body));
    assert_eq!(r.status, 413, "{}", r.text());
    assert_eq!(echo.calls.load(Ordering::SeqCst), 0);
    server.shutdown();
}

fn no_backend() -> Arc<dyn oss_ext::host::Backend> {
    Arc::new(oss_ext::host::NoBackend)
}

fn served(router: Router) -> Server {
    let budget = MemoryBudget::new(&support::budget_config());
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    Server::start(listener, support::server_config(), router, &budget).expect("starts")
}

// docs/specs/plugin-system AC-11: the status route says which plugin serves and why another does not.
#[test]
fn the_status_route_lists_each_plugin_and_why_one_is_refused() {
    let echo: Arc<dyn NativeInstance> = Arc::new(Echo {
        calls: AtomicUsize::new(0),
    });
    let linked = HashMap::from([("echo".to_owned(), echo)]);
    let policy = r#"{"plugins":[{"id":"echo","tier":"native"},{"id":"gone","tier":"native"}]}"#;
    let router = install(
        Router::new(),
        policy,
        &linked,
        &no_backend(),
        || 0,
        &oss_node::lifecycle_bus::Bus::default(),
    )
    .expect("installs");
    let server = served(router);
    let r = support::request(
        server.local_addr(),
        "GET",
        "/_plugins/_serverless/plugins",
        None,
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let v: serde_json::Value = serde_json::from_str(&r.text()).expect("json");
    let list = v["plugins"].as_array().expect("array");
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["id"], "echo");
    assert_eq!(list[0]["state"], "ready");
    assert_eq!(list[0]["breaker"], "closed");
    assert!(list[0]["events"].is_null(), "it subscribed to no event");
    assert_eq!(list[1]["id"], "gone");
    assert_eq!(list[1]["state"], "refused");
    assert!(list[1]["reason"].is_string());
    let r = support::request(server.local_addr(), "POST", "/_plugins/echo/x", Some(b"ok"));
    assert_eq!(r.status, 201, "a ready plugin serves");
    server.shutdown();
}

#[test]
fn plugin_status_names_each_points_activation_and_unimplemented_capabilities() {
    use oss_ext::Capability;
    use oss_ext::host::{Backend, HostError, Who};

    struct Plugin;
    impl NativeInstance for Plugin {
        fn manifest(&self) -> Vec<u8> {
            br#"{"plugin":{"id":"test","version":"1.0.0","api":"1.0"},
                "points":[{"name":"rest","version":1},{"name":"lifecycle","version":1}],
                "capabilities":["search","identity","log"]}"#
                .to_vec()
        }

        fn call(&self, _: &str, _: &[u8], _: usize) -> Result<Vec<u8>, CallError> {
            panic!("status must not call a plugin");
        }
    }

    struct SearchOnly;
    impl Backend for SearchOnly {
        fn supports(&self, capability: &Capability) -> bool {
            *capability == Capability::Search
        }

        fn call(&self, _: &Who<'_>, _: &str, _: &[u8]) -> Result<Vec<u8>, HostError> {
            panic!("status must not perform a host operation");
        }
    }

    let linked = HashMap::from([(
        "test".to_owned(),
        Arc::new(Plugin) as Arc<dyn NativeInstance>,
    )]);
    let policy =
        r#"{"plugins":[{"id":"test","tier":"native","grants":["search","identity","log"]}]}"#;
    let router = install(
        Router::new(),
        policy,
        &linked,
        &(Arc::new(SearchOnly) as Arc<dyn Backend>),
        || 0,
        &oss_node::lifecycle_bus::Bus::default(),
    )
    .expect("installs");
    let server = served(router);
    let reply = support::request(
        server.local_addr(),
        "GET",
        oss_node::plugins::STATUS_PATH,
        None,
    );
    assert_eq!(reply.status, 200);
    let status: serde_json::Value = serde_json::from_str(&reply.text()).expect("json");
    let plugin = &status["plugins"][0];
    assert_eq!(plugin["state"], "ready");
    assert_eq!(
        plugin["points"],
        serde_json::json!([
            {"name": "rest", "version": 1, "activation": "registry"},
            {"name": "lifecycle", "version": 1, "activation": "registry"}
        ])
    );
    assert_eq!(
        plugin["capabilities"],
        serde_json::json!([
            {"name": "search", "implemented": true},
            {"name": "identity", "implemented": false},
            {"name": "log", "implemented": false}
        ])
    );
    server.shutdown();
}

// A manifest naming a point the node has no dispatcher for is refused at load.
#[test]
fn a_plugin_naming_a_reserved_point_is_refused_at_load() {
    struct Plugin;
    impl NativeInstance for Plugin {
        fn manifest(&self) -> Vec<u8> {
            br#"{"plugin":{"id":"test","version":"1.0.0","api":"1.0"},
                "points":[{"name":"rest","version":1},{"name":"query","version":1}]}"#
                .to_vec()
        }

        fn call(&self, _: &str, _: &[u8], _: usize) -> Result<Vec<u8>, CallError> {
            panic!("a refused plugin is never called");
        }
    }
    let linked = HashMap::from([(
        "test".to_owned(),
        Arc::new(Plugin) as Arc<dyn NativeInstance>,
    )]);
    let policy = r#"{"plugins":[{"id":"test","tier":"native"}]}"#;
    let router = install(
        Router::new(),
        policy,
        &linked,
        &no_backend(),
        || 0,
        &oss_node::lifecycle_bus::Bus::default(),
    )
    .expect("installs");
    let server = served(router);
    let reply = support::request(
        server.local_addr(),
        "GET",
        oss_node::plugins::STATUS_PATH,
        None,
    );
    let status: serde_json::Value = serde_json::from_str(&reply.text()).expect("json");
    let plugin = &status["plugins"][0];
    assert_eq!(plugin["state"], "refused");
    let reason = plugin["reason"].as_str().expect("reason");
    assert!(reason.contains("point `query` is reserved"), "{reason}");
    server.shutdown();
}

// `metrics` has no host call yet, so a plugin asking for it is refused at load.
#[test]
fn a_plugin_asking_for_the_metrics_capability_is_refused_at_load() {
    struct Plugin;
    impl NativeInstance for Plugin {
        fn manifest(&self) -> Vec<u8> {
            br#"{"plugin":{"id":"test","version":"1.0.0","api":"1.0"},
                "points":[{"name":"rest","version":1}],"capabilities":["metrics"]}"#
                .to_vec()
        }

        fn call(&self, _: &str, _: &[u8], _: usize) -> Result<Vec<u8>, CallError> {
            panic!("a refused plugin is never called");
        }
    }
    let linked = HashMap::from([(
        "test".to_owned(),
        Arc::new(Plugin) as Arc<dyn NativeInstance>,
    )]);
    let router = install(
        Router::new(),
        r#"{"plugins":[{"id":"test","tier":"native","grants":["metrics"]}]}"#,
        &linked,
        &no_backend(),
        || 0,
        &oss_node::lifecycle_bus::Bus::default(),
    )
    .expect("installs");
    let server = served(router);
    let reply = support::request(
        server.local_addr(),
        "GET",
        oss_node::plugins::STATUS_PATH,
        None,
    );
    let status: serde_json::Value = serde_json::from_str(&reply.text()).expect("json");
    assert_eq!(status["plugins"][0]["state"], "refused");
    assert!(
        status["plugins"][0]["reason"]
            .as_str()
            .expect("reason")
            .contains("`metrics` is not implemented")
    );
    server.shutdown();
}

// docs/specs/plugin-system AC-3: no policy loads nothing; a bad policy is refused whole.
#[test]
fn an_empty_policy_loads_nothing_and_a_bad_one_is_refused() {
    let router = install(
        Router::new(),
        "  ",
        &HashMap::new(),
        &no_backend(),
        || 0,
        &oss_node::lifecycle_bus::Bus::default(),
    )
    .expect("installs");
    let server = served(router);
    let r = support::request(
        server.local_addr(),
        "GET",
        "/_plugins/_serverless/plugins",
        None,
    );
    assert_eq!(r.status, 200);
    assert_eq!(r.text(), r#"{"plugins":[]}"#);
    server.shutdown();
    let bad = install(
        Router::new(),
        "{not json",
        &HashMap::new(),
        &no_backend(),
        || 0,
        &oss_node::lifecycle_bus::Bus::default(),
    );
    assert!(matches!(bad, Err(InstallError::Policy(_))));
}
