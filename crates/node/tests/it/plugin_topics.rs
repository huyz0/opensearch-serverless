//! docs/specs/plugin-change-hint AC-7, AC-8: a plugin that has no host call
//! (an out-of-process one) has the host register the topics its manifest names
//! and names a change through one admin route.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use oss_ext::CallError;
use oss_ext::host::HostError;
use oss_ext::meta_topics::TopicSink;
use oss_ext::native::NativeInstance;
use oss_node::lifecycle_bus::Bus;
use oss_node::plugins::{Registry, install, mount_topics};
use oss_rest::Router;

const MANIFEST: &str = r#"{"plugin":{"id":"remote","version":"1.0.0","api":"1.0"},
"points":[{"name":"lifecycle","version":1}],
"events":["meta.changed"],
"topics":["schedules"]}"#;

struct Remote;

impl NativeInstance for Remote {
    fn manifest(&self) -> Vec<u8> {
        MANIFEST.as_bytes().to_vec()
    }

    fn call(&self, _: &str, _: &[u8], _: usize) -> Result<Vec<u8>, CallError> {
        Ok(Vec::new())
    }
}

#[derive(Default)]
struct Rec(Mutex<Vec<String>>);

impl TopicSink for Rec {
    fn register(&self, plugin: &str, name: &str) -> Result<(), HostError> {
        self.0
            .lock()
            .expect("log")
            .push(format!("reg {plugin}/{name}"));
        Ok(())
    }
    fn changed(&self, plugin: &str, name: &str) -> Result<(), HostError> {
        self.0
            .lock()
            .expect("log")
            .push(format!("chg {plugin}/{name}"));
        Ok(())
    }
}

fn serve(policy: &str, sink: Arc<Rec>) -> oss_rest::Server {
    let linked: HashMap<String, Arc<dyn NativeInstance>> = HashMap::from([(
        "remote".to_owned(),
        Arc::new(Remote) as Arc<dyn NativeInstance>,
    )]);
    let backend: Arc<dyn oss_ext::host::Backend> = Arc::new(oss_ext::host::NoBackend);
    let bus = Bus::default();
    let router = install(Router::new(), policy, &linked, &backend, || 0, &bus).expect("installs");
    let registry: Arc<Registry> = bus.registry().expect("registry");
    let router = mount_topics(router, &registry, sink as Arc<dyn TopicSink>).expect("mounts");
    let budget = oss_mem::MemoryBudget::new(&crate::support::budget_config());
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("binds");
    oss_rest::Server::start(listener, crate::support::server_config(), router, &budget)
        .expect("starts")
}

const ANNOUNCE: &str = "/_plugins/_serverless/plugins/remote/topics/schedules/_changed";

#[test]
fn the_host_registers_the_declared_topics_and_the_route_names_one_changed() {
    let sink = Arc::new(Rec::default());
    let server = serve(
        r#"{"plugins":[{"id":"remote","tier":"native"}]}"#,
        sink.clone(),
    );
    assert_eq!(*sink.0.lock().expect("log"), ["reg remote/schedules"]);
    let r = crate::support::request(server.local_addr(), "POST", ANNOUNCE, None);
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(
        *sink.0.lock().expect("log"),
        ["reg remote/schedules", "chg remote/schedules"]
    );
    server.shutdown();
}

#[test]
fn a_topic_the_plugin_did_not_declare_or_a_plugin_that_is_not_there_is_not_found() {
    let sink = Arc::new(Rec::default());
    let server = serve(
        r#"{"plugins":[{"id":"remote","tier":"native"}]}"#,
        sink.clone(),
    );
    for path in [
        "/_plugins/_serverless/plugins/remote/topics/other/_changed",
        "/_plugins/_serverless/plugins/nobody/topics/schedules/_changed",
        "/_plugins/_serverless/plugins/remote/topics/A%2Fb/_changed",
    ] {
        let r = crate::support::request(server.local_addr(), "POST", path, None);
        assert_eq!(r.status, 404, "{path}: {}", r.text());
    }
    assert_eq!(*sink.0.lock().expect("log"), ["reg remote/schedules"]);
    server.shutdown();
}
