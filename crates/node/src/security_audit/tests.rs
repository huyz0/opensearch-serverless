use super::*;
use crate::security_setting::read_audit;
use std::sync::mpsc::sync_channel;
use std::time::{Duration, Instant};

fn settings(pairs: &[(&str, &str)]) -> AuditSettings {
    read_audit(&|k: &str| {
        pairs
            .iter()
            .find(|(n, _)| *n == k)
            .map(|(_, v)| (*v).to_owned())
    })
    .expect("valid")
}

fn event<'a>(category: Category) -> Event<'a> {
    Event {
        category,
        user: Some("al\"ice"),
        roles: None,
        method: "GET",
        path: "/x",
        pattern: Some("/x"),
        status: Some(403),
        source: None,
        remote: None,
    }
}

pub(super) fn wait_for(buf: &Arc<Mutex<Vec<u8>>>, lines: usize) -> String {
    let until = Instant::now().checked_add(Duration::from_secs(5)).unwrap();
    loop {
        let text = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        if text.lines().count() >= lines || Instant::now() > until {
            return text;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

// docs/specs/security-complete AC-47
#[test]
fn a_line_is_json_with_the_event_and_no_more() {
    let buf = Arc::new(Mutex::new(Vec::new()));
    let audit = Audit::start(
        settings(&[]),
        Some(Box::new(Shared(Arc::clone(&buf)))),
        Box::new(|| 7),
    )
    .unwrap();
    audit.record(&event(Category::FailedLogin));
    let text = wait_for(&buf, 1);
    assert_eq!(
        text,
        "{\"audit_category\":\"FAILED_LOGIN\",\"audit_timestamp\":7,\"audit_request_effective_user\":\"al\\\"ice\",\"audit_request_method\":\"GET\",\"audit_rest_request_path\":\"/x\",\"audit_request_route\":\"/x\",\"audit_request_status\":403}\n"
    );
}

// docs/specs/security-complete AC-48
// docs/specs/security-parity AC-17
#[test]
fn the_remote_address_is_written_when_the_edge_vouched_for_one() {
    let buf = Arc::new(Mutex::new(Vec::new()));
    let audit = Audit::start(
        settings(&[]),
        Some(Box::new(Shared(Arc::clone(&buf)))),
        Box::new(|| 7),
    )
    .unwrap();
    let mut e = event(Category::FailedLogin);
    e.remote = Some("2001:db8::7".parse().unwrap());
    audit.record(&e);
    let text = wait_for(&buf, 1);
    assert!(
        text.contains(
            ",\"audit_request_remote_address\":\"2001:db8::7\",\"audit_request_status\":403}"
        ),
        "{text}"
    );
}

#[test]
fn only_the_enabled_categories_are_written() {
    let buf = Arc::new(Mutex::new(Vec::new()));
    let audit = Audit::start(
        settings(&[]),
        Some(Box::new(Shared(Arc::clone(&buf)))),
        Box::new(|| 0),
    )
    .unwrap();
    assert!(audit.enabled(Category::FailedLogin));
    assert!(audit.enabled(Category::MissingPrivileges));
    assert!(!audit.enabled(Category::Authenticated));
    assert!(!audit.enabled(Category::GrantedPrivileges));
    audit.record(&event(Category::GrantedPrivileges));
    audit.record(&event(Category::MissingPrivileges));
    let text = wait_for(&buf, 1);
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(text.contains("MISSING_PRIVILEGES"), "{text}");
}

// docs/specs/security-complete AC-50
#[test]
fn none_writes_nothing_and_a_bad_setting_is_named() {
    let s = settings(&[("OSS_SECURITY_AUDIT_CATEGORIES", "NONE")]);
    assert!(!s.any());
    let audit = Audit::start(s, None, Box::new(|| 0)).unwrap();
    audit.record(&event(Category::FailedLogin));
    assert!(audit.describe().contains("\"enabled\":false"));
    let bad = |k: &str, v: &str| read_audit(&|n: &str| (n == k).then(|| v.to_owned())).unwrap_err();
    assert!(bad("OSS_SECURITY_AUDIT_CATEGORIES", "FAILED_LOGIN,BOGUS").contains("BOGUS"));
    assert!(bad("OSS_SECURITY_AUDIT_QUEUE", "0").contains("OSS_SECURITY_AUDIT_QUEUE"));
    assert!(bad("OSS_SECURITY_AUDIT_QUEUE", "16385").contains("OSS_SECURITY_AUDIT_QUEUE"));
    let all = settings(&[(
        "OSS_SECURITY_AUDIT_CATEGORIES",
        "failed_login, authenticated, missing_privileges, granted_privileges",
    )]);
    assert_eq!(all.names().len(), 4);
}

struct Blocked(std::sync::mpsc::Receiver<()>);

impl Write for Blocked {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let _ = self.0.recv();
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// docs/specs/security-complete AC-49
#[test]
fn a_full_queue_drops_and_counts_without_blocking() {
    let (release, gate) = sync_channel(1);
    let audit = Audit::start(
        settings(&[("OSS_SECURITY_AUDIT_QUEUE", "1")]),
        Some(Box::new(Blocked(gate))),
        Box::new(|| 0),
    )
    .unwrap();
    let started = Instant::now();
    for _ in 0..10 {
        audit.record(&event(Category::FailedLogin));
    }
    assert!(started.elapsed() < Duration::from_secs(2));
    // One line is in the sink's hands and one in the queue at most.
    assert!(audit.dropped() >= 8, "{}", audit.describe());
    assert!(
        audit
            .describe()
            .contains(&format!("\"dropped\":{}", audit.dropped()))
    );
    drop(release);
}

#[test]
fn long_and_control_text_is_cut_and_escaped() {
    let buf = Arc::new(Mutex::new(Vec::new()));
    let audit = Audit::start(
        settings(&[]),
        Some(Box::new(Shared(Arc::clone(&buf)))),
        Box::new(|| 0),
    )
    .unwrap();
    let long = "é".repeat(400);
    let mut e = event(Category::FailedLogin);
    e.path = &long;
    e.user = Some("a\nb\\");
    audit.record(&e);
    let text = wait_for(&buf, 1);
    assert!(text.contains("a\\u000ab\\\\"), "{text}");
    assert!(text.len() < 1024, "{}", text.len());
    assert!(text.is_char_boundary(text.len()));
}

#[test]
fn a_tokens_roles_are_cut_at_a_byte_bound() {
    let buf = Arc::new(Mutex::new(Vec::new()));
    let audit = Audit::start(
        settings(&[]),
        Some(Box::new(Shared(Arc::clone(&buf)))),
        Box::new(|| 0),
    )
    .unwrap();
    let roles: Vec<String> = (0..500)
        .map(|i| format!("{i}{}", "r".repeat(200)))
        .collect();
    let mut e = event(Category::FailedLogin);
    e.roles = Some(&roles);
    audit.record(&e);
    let text = wait_for(&buf, 1);
    assert!(text.len() < 2048, "{}", text.len());
    assert!(text.contains("\"audit_trace_roles\":[\"0r"), "{text}");
}

#[test]
fn a_sink_that_refuses_a_line_counts_it_as_dropped() {
    struct Refuses;
    impl Write for Refuses {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("disk full"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let audit = Audit::start(settings(&[]), Some(Box::new(Refuses)), Box::new(|| 0)).unwrap();
    audit.record(&event(Category::FailedLogin));
    let until = Instant::now().checked_add(Duration::from_secs(5)).unwrap();
    while audit.dropped() == 0 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(audit.dropped(), 1);
}

// The queue size in force is the register's, not the start's.
#[test]
fn the_queue_limit_follows_the_register() {
    use crate::security_runtime::SecurityRuntime;
    let blobs: Arc<dyn oss_blob::BlobStore> = Arc::new(oss_blob::Emulator::new(1 << 24, 0));
    let budget = oss_mem::MemoryBudget::new(
        &oss_mem::BudgetConfig::new(64 << 20)
            .with_pool(oss_mem::Pool::RequestBodies, 32 << 20)
            .expect("config"),
    );
    let runtime = Arc::new(SecurityRuntime::new());
    let state = Arc::new(
        SecurityState::new(
            &blobs,
            "",
            1 << 12,
            10_000,
            ("admin".into(), "x".into()),
            &budget,
            Arc::new(|| 0),
        )
        .expect("state")
        .with_runtime(Arc::clone(&runtime)),
    );
    let (release, gate) = sync_channel(1);
    let audit = Audit::start_with(
        settings(&[("OSS_SECURITY_AUDIT_QUEUE", "1")]),
        Some(Box::new(Blocked(gate))),
        Box::new(|| 0),
        Some((state, Arc::clone(&runtime))),
    )
    .unwrap();
    assert_eq!(
        audit.limit(),
        1,
        "the start's value until the register sets one"
    );
    runtime.apply(&std::collections::BTreeMap::from([(
        "serverless.security.audit.queue_size".to_owned(),
        "500".to_owned(),
    )]));
    assert_eq!(audit.limit(), 500);
    for _ in 0..20 {
        audit.record(&event(Category::FailedLogin));
    }
    assert!(audit.dropped() < 5, "{}", audit.describe());
    assert!(audit.describe().contains("\"queue\":500"));
    drop(release);
}
