//! The `meta.register` and `meta.changed` operations (docs/specs/plugin-change-hint):
//! the capability, the name rule and the backend that routes them to a sink.

use std::sync::{Arc, Mutex};

use oss_ext::Tier;
use oss_ext::host::{Backend, CallHost, Host, HostError, NoBackend, Who};
use oss_ext::meta_topics::{MAX_NAME_BYTES, TopicBackend, TopicSink, valid_name};
use oss_ext::{Budget, Capability};

#[derive(Default)]
struct Rec(Mutex<Vec<String>>);

impl TopicSink for Rec {
    fn register(&self, plugin: &str, name: &str) -> Result<(), HostError> {
        self.0
            .lock()
            .expect("log")
            .push(format!("reg {plugin} {name}"));
        Ok(())
    }
    fn changed(&self, plugin: &str, name: &str) -> Result<(), HostError> {
        self.0
            .lock()
            .expect("log")
            .push(format!("chg {plugin} {name}"));
        Ok(())
    }
}

fn who(grants: &[Capability]) -> Who<'_> {
    Who {
        plugin: "alerting",
        tenant: "",
        grants,
    }
}

#[test]
fn the_capability_parses_and_a_sandbox_or_native_plugin_may_hold_it_but_not_an_out_of_process_one()
{
    assert_eq!(
        Capability::parse("meta.topics"),
        Some(Capability::MetaTopics)
    );
    assert!(Capability::MetaTopics.allowed_on(Tier::Native));
    assert!(Capability::MetaTopics.allowed_on(Tier::Wasm));
    assert!(!Capability::MetaTopics.allowed_on(Tier::Grpc));
}

#[test]
fn a_name_is_short_plain_and_never_a_path() {
    for good in ["schedules", "a", "policy-set.v2", "x_1"] {
        assert!(valid_name(good), "{good}");
    }
    let long = "a".repeat(MAX_NAME_BYTES + 1);
    for bad in ["", "a/b", "A", "a b", "..", "a\u{e9}", long.as_str()] {
        assert!(!valid_name(bad), "{bad:?}");
    }
    assert!(valid_name(&"a".repeat(MAX_NAME_BYTES)));
}

#[test]
fn the_operations_reach_the_sink_with_the_plugin_and_the_name_and_cost_no_budget() {
    let sink = Arc::new(Rec::default());
    let backend = TopicBackend::new(sink.clone(), Arc::new(NoBackend));
    let grants = [Capability::MetaTopics];
    let host = CallHost::new(who(&grants), Budget::default(), &backend);
    assert_eq!(host.call("meta.register", b"schedules", 8), Ok(Vec::new()));
    assert_eq!(host.call("meta.changed", b"schedules", 8), Ok(Vec::new()));
    assert_eq!(
        *sink.0.lock().expect("log"),
        ["reg alerting schedules", "chg alerting schedules"]
    );
}

#[test]
fn a_bad_name_is_refused_before_the_sink_and_without_the_grant_nothing_runs() {
    let sink = Arc::new(Rec::default());
    let backend = TopicBackend::new(sink.clone(), Arc::new(NoBackend));
    let grants = [Capability::MetaTopics];
    let host = CallHost::new(who(&grants), Budget::default(), &backend);
    assert_eq!(
        host.call("meta.changed", b"a/b", 8),
        Err(HostError::Invalid)
    );
    assert_eq!(
        host.call("meta.register", &[0xff], 8),
        Err(HostError::Invalid)
    );
    let none: [Capability; 0] = [];
    let host = CallHost::new(who(&none), Budget::default(), &backend);
    assert_eq!(host.call("meta.changed", b"ok", 8), Err(HostError::Denied));
    assert!(sink.0.lock().expect("log").is_empty());
}

#[test]
fn every_other_operation_goes_to_the_backend_behind() {
    struct Behind;
    impl Backend for Behind {
        fn call(&self, _: &Who<'_>, op: &str, _: &[u8]) -> Result<Vec<u8>, HostError> {
            Ok(op.as_bytes().to_vec())
        }
    }
    let backend = TopicBackend::new(Arc::new(Rec::default()), Arc::new(Behind));
    let grants = [Capability::Log];
    let host = CallHost::new(who(&grants), Budget::default(), &backend);
    assert_eq!(host.call("log", b"x", 8), Ok(b"log".to_vec()));
}
