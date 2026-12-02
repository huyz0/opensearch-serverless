//! The adapter over a linked-in plugin and the real guard
//! (docs/specs/membership-plugin-point AC-3 to AC-6).

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use oss_ext::CallError;
use oss_ext::membership::{Answer, Call, Candidate as Wire};
use oss_ext::native::NativeInstance;

use super::*;
use crate::plugins::Policy;

const MANIFEST: &str = r#"{"plugin":{"id":"kube","version":"1.0.0","api":"1.0"},"points":[{"name":"membership","version":1}]}"#;

/// A platform that lists one pod, and what it was asked.
struct Platform {
    calls: Mutex<Vec<Call>>,
    count: AtomicUsize,
    failing: bool,
    changed: bool,
    garbage: bool,
}

impl Platform {
    fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            count: AtomicUsize::new(0),
            failing: false,
            changed: true,
            garbage: false,
        }
    }
}

impl NativeInstance for Platform {
    fn manifest(&self) -> Vec<u8> {
        MANIFEST.as_bytes().to_vec()
    }

    fn call(&self, point: &str, input: &[u8], _: usize) -> Result<Vec<u8>, CallError> {
        assert_eq!(point, "membership");
        self.count.fetch_add(1, Ordering::SeqCst);
        if self.failing {
            return Err(CallError::trap("down"));
        }
        if self.garbage {
            return Ok(vec![9, 9]);
        }
        let call = Call::decode(input).expect("the host sends a valid call");
        self.calls.lock().expect("lock").push(call.clone());
        let pod = Wire {
            node_id: None,
            address: "10.0.0.7:9300".into(),
        };
        let answer = match call {
            Call::Start(_) => Answer {
                token: 1,
                items: Some(vec![pod]),
            },
            Call::Poll(_) if self.changed => Answer {
                token: 2,
                items: Some(vec![pod]),
            },
            Call::Poll(after) => Answer {
                token: after,
                items: None,
            },
            Call::Stop(_) => return Ok(Vec::new()),
        };
        Ok(answer.encode())
    }
}

fn registry(platform: &Arc<Platform>, policy: &str) -> Registry {
    let linked: HashMap<String, Arc<dyn NativeInstance>> = HashMap::from([(
        "kube".to_owned(),
        Arc::clone(platform) as Arc<dyn NativeInstance>,
    )]);
    Registry::load(&Policy::parse(policy).expect("policy"), &linked, &[])
}

const POLICY: &str = r#"{"plugins":[{"id":"kube","tier":"native"}]}"#;

fn now() -> u64 {
    0
}

fn provider(platform: &Arc<Platform>) -> PluginProvider {
    PluginProvider::of(
        &registry(platform, POLICY),
        "kube",
        Duration::from_secs(2),
        now,
    )
    .expect("a provider")
}

fn me() -> Candidate {
    Candidate {
        node_id: Some("n1".into()),
        address: "10.0.0.1:9300".into(),
    }
}

#[test]
fn start_poll_and_stop_reach_the_plugin_as_the_point_and_answers_come_back() {
    let platform = Arc::new(Platform::new());
    let p = provider(&platform);
    let first = p.start(&me()).expect("start");
    assert_eq!((first.token, first.items.len()), (Token(1), 1));
    assert_eq!(first.items[0].node_id, None, "an empty id is no id");
    let changed = p.poll(Token(1)).expect("poll").expect("changed");
    assert_eq!(changed.token, Token(2));
    p.stop(&me());
    let calls = platform.calls.lock().expect("lock").clone();
    let sent = Wire {
        node_id: Some("n1".into()),
        address: "10.0.0.1:9300".into(),
    };
    assert_eq!(
        calls,
        vec![Call::Start(sent.clone()), Call::Poll(1), Call::Stop(sent)]
    );
    assert_eq!(p.period(), Some(Duration::from_secs(2)));
}

#[test]
fn an_unchanged_poll_is_none() {
    let platform = Arc::new(Platform {
        changed: false,
        ..Platform::new()
    });
    assert_eq!(provider(&platform).poll(Token(5)), Ok(None));
}

#[test]
fn a_failed_call_is_unavailable_and_a_bad_answer_is_malformed() {
    let failing = Arc::new(Platform {
        failing: true,
        ..Platform::new()
    });
    assert!(matches!(
        provider(&failing).poll(Token(0)),
        Err(ProviderError::Unavailable(_))
    ));
    let garbage = Arc::new(Platform {
        garbage: true,
        ..Platform::new()
    });
    assert!(matches!(
        provider(&garbage).poll(Token(0)),
        Err(ProviderError::Malformed(_))
    ));
}

#[test]
fn five_failures_open_the_breaker_and_an_open_breaker_makes_no_call() {
    let platform = Arc::new(Platform {
        failing: true,
        ..Platform::new()
    });
    let p = provider(&platform);
    for _ in 0..5 {
        assert!(p.poll(Token(0)).is_err());
    }
    assert_eq!(platform.count.load(Ordering::SeqCst), 5);
    for _ in 0..20 {
        assert!(matches!(
            p.poll(Token(0)),
            Err(ProviderError::Unavailable(_))
        ));
    }
    assert_eq!(
        platform.count.load(Ordering::SeqCst),
        5,
        "no call while open"
    );
}

#[test]
fn a_plugin_that_is_missing_refused_or_not_serving_the_point_is_not_a_provider() {
    let platform = Arc::new(Platform::new());
    let r = registry(&platform, POLICY);
    let err = |id: &str| PluginProvider::of(&r, id, Duration::from_secs(2), now).err();
    assert!(
        err("absent")
            .expect("missing")
            .contains("not in the policy")
    );
    let none = Registry::load(
        &Policy::parse(POLICY).expect("policy"),
        &HashMap::new(),
        &[],
    );
    let refused = PluginProvider::of(&none, "kube", Duration::from_secs(2), now).err();
    assert!(refused.expect("refused").contains("refused"));
    let rest = r#"{"plugin":{"id":"kube","version":"1.0.0","api":"1.0"},"points":[{"name":"rest","version":1}]}"#;
    struct Rest(String);
    impl NativeInstance for Rest {
        fn manifest(&self) -> Vec<u8> {
            self.0.clone().into_bytes()
        }
        fn call(&self, _: &str, _: &[u8], _: usize) -> Result<Vec<u8>, CallError> {
            Ok(Vec::new())
        }
    }
    let linked: HashMap<String, Arc<dyn NativeInstance>> = HashMap::from([(
        "kube".to_owned(),
        Arc::new(Rest(rest.to_owned())) as Arc<dyn NativeInstance>,
    )]);
    let r = Registry::load(&Policy::parse(POLICY).expect("policy"), &linked, &[]);
    let why = PluginProvider::of(&r, "kube", Duration::from_secs(2), now).err();
    assert!(why.expect("not serving").contains("does not serve"));
}

/// Counts every operation a plugin asks of the node.
#[derive(Default)]
struct Asked(AtomicUsize);

impl oss_ext::host::Backend for Asked {
    fn call(
        &self,
        _: &oss_ext::host::Who<'_>,
        _: &str,
        _: &[u8],
    ) -> Result<Vec<u8>, oss_ext::host::HostError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(oss_ext::host::HostError::Unavailable)
    }
}

#[test]
fn an_hour_of_polls_costs_one_plugin_call_each_and_asks_the_node_for_nothing() {
    let platform = Arc::new(Platform {
        changed: false,
        ..Platform::new()
    });
    let asked = Arc::new(Asked::default());
    let linked: HashMap<String, Arc<dyn NativeInstance>> = HashMap::from([(
        "kube".to_owned(),
        Arc::clone(&platform) as Arc<dyn NativeInstance>,
    )]);
    let backend = Arc::clone(&asked) as Arc<dyn oss_ext::host::Backend>;
    let registry = Registry::load_with(
        &Policy::parse(POLICY).expect("policy"),
        &linked,
        &[],
        &backend,
    );
    let p = PluginProvider::of(&registry, "kube", Duration::from_secs(2), now).expect("provider");
    p.start(&me()).expect("start");
    for _ in 0..1_800 {
        assert_eq!(p.poll(Token(1)), Ok(None));
    }
    assert_eq!(platform.count.load(Ordering::SeqCst), 1_801);
    assert_eq!(
        asked.0.load(Ordering::SeqCst),
        0,
        "no host operation, so no blob request"
    );
}
