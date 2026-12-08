//! The `identity` and `log` operations (ADR 0197, cleanup 6).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use oss_ext::Capability;
use oss_ext::caller::{CallerBackend, LogSink, MAX_LINE_BYTES, MAX_LINES_PER_SECOND};
use oss_ext::host::{Backend, HostError, NoBackend, Who};

static NOW: AtomicU64 = AtomicU64::new(0);
fn now() -> u64 {
    NOW.load(Ordering::SeqCst)
}

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);
impl LogSink for Lines {
    fn line(&self, plugin: &str, line: &str) {
        self.0
            .lock()
            .expect("lines")
            .push(format!("{plugin}: {line}"));
    }
}

fn who<'a>(plugin: &'a str, tenant: &'a str) -> Who<'a> {
    Who {
        plugin,
        tenant,
        grants: &[Capability::Identity, Capability::Log],
    }
}

#[test]
fn identity_answers_the_tenant_and_log_writes_a_clean_line() {
    let lines = Arc::new(Lines::default());
    let b = CallerBackend::new(lines.clone(), Arc::new(NoBackend), now);
    assert!(b.supports(&Capability::Identity) && b.supports(&Capability::Log));
    assert!(!b.supports(&Capability::Metrics));
    assert_eq!(b.call(&who("p", "t1"), "identity", b"").unwrap(), b"t1");
    assert_eq!(b.call(&who("p", ""), "identity", b"").unwrap(), b"");
    b.call(&who("p", "t1"), "log", b"hello\x1b[31m world")
        .unwrap();
    assert_eq!(lines.0.lock().unwrap()[0], "p: hello?[31m world");
}

#[test]
fn a_long_line_is_refused_and_an_unknown_operation_goes_behind() {
    let b = CallerBackend::new(Arc::new(Lines::default()), Arc::new(NoBackend), now);
    let long = vec![b'x'; MAX_LINE_BYTES + 1];
    assert_eq!(
        b.call(&who("p", "t"), "log", &long),
        Err(HostError::TooLarge)
    );
    assert!(b.call(&who("p", "t"), "state.get", b"k").is_err());
}

#[test]
fn a_plugin_is_held_to_its_lines_a_second_and_gets_a_new_second() {
    let lines = Arc::new(Lines::default());
    let b = CallerBackend::new(lines.clone(), Arc::new(NoBackend), now);
    NOW.store(5_000, Ordering::SeqCst);
    for _ in 0..MAX_LINES_PER_SECOND {
        b.call(&who("loud", "t"), "log", b"x").unwrap();
    }
    assert_eq!(
        b.call(&who("loud", "t"), "log", b"x"),
        Err(HostError::Budget)
    );
    b.call(&who("quiet", "t"), "log", b"x")
        .expect("another plugin has its own window");
    NOW.store(6_000, Ordering::SeqCst);
    b.call(&who("loud", "t"), "log", b"x")
        .expect("a new second");
    assert_eq!(
        lines.0.lock().unwrap().len(),
        MAX_LINES_PER_SECOND as usize + 2
    );
}
