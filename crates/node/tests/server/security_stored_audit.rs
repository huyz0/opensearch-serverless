//! The editable audit configuration and its index sink
//! (docs/specs/security-parity/SPEC.md, slice 9).

use crate::security_stored_config::{ADMIN, Rig, call, make_user, rig, settings};

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_blob::BlobStore as _;
use oss_ext::doc_sink::{Doc, DocResult, DocSink};
use oss_ext::host::HostError;
use serde_json::Value;

fn log(r: &Rig) -> String {
    String::from_utf8_lossy(&r.lines.lock().expect("lock")).into_owned()
}

fn wait_for(r: &Rig, needle: &str) -> String {
    let until = Instant::now().checked_add(Duration::from_secs(5)).unwrap();
    loop {
        let text = log(r);
        if text.contains(needle) || Instant::now() > until {
            return text;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

const ENABLE: &str = r#"{"enabled":true,"audit":{"disabled_categories":["AUTHENTICATED","GRANTED_PRIVILEGES"],"ignore_users":["quiet"]}}"#;

// docs/specs/security-parity AC-40
#[test]
fn get_answers_the_plugins_shape_with_this_nodes_counters() {
    let r = rig();
    // Until a configuration is stored the node's own settings answer.
    let before = call(&r, ADMIN, "GET", "/audit", None);
    assert!(before.1.contains(r#""sink":"#), "{}", before.1);
    assert_eq!(call(&r, ADMIN, "PUT", "/audit/config", Some("{}")).0, 200);
    let got = call(&r, ADMIN, "GET", "/audit", None);
    assert_eq!(got.0, 200, "{}", got.1);
    let body: Value = serde_json::from_str(&got.1).expect("json");
    assert_eq!(body["_readonly"], serde_json::json!([]));
    assert_eq!(body["config"]["enabled"], false);
    assert_eq!(body["config"]["audit"]["ignore_users"][0], "kibanaserver");
    assert_eq!(body["stats"]["dropped"], 0);
}

// docs/specs/security-parity AC-40
#[test]
fn a_stored_configuration_switches_categories_and_users_without_a_restart() {
    let r = rig();
    make_user(&r, "quiet");
    assert_eq!(call(&r, "nobody:wrong", "GET", "/audit", None).0, 401);
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        !log(&r).contains("FAILED_LOGIN"),
        "nothing is recorded until configured"
    );
    let put = call(&r, ADMIN, "PUT", "/audit/config", Some(ENABLE));
    assert_eq!(put.0, 200, "{}", put.1);
    assert_eq!(call(&r, "nobody:wrong", "GET", "/audit", None).0, 401);
    let text = wait_for(&r, "FAILED_LOGIN");
    assert!(
        text.contains(r#""audit_category":"FAILED_LOGIN""#),
        "{text}"
    );
    assert_eq!(call(&r, "quiet:wrong", "GET", "/audit", None).0, 401);
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        !log(&r).contains("quiet"),
        "an ignored user is not recorded"
    );
    // The static administrator is admitted: AUTHENTICATED is disabled.
    assert_eq!(call(&r, ADMIN, "GET", "/audit", None).0, 200);
    assert!(!log(&r).contains("AUTHENTICATED"));
}

// docs/specs/security-parity AC-41
#[test]
fn a_change_is_on_record_even_when_it_switches_auditing_off() {
    let r = rig();
    let off = call(
        &r,
        ADMIN,
        "PUT",
        "/audit/config",
        Some(r#"{"enabled":false}"#),
    );
    assert_eq!(off.0, 200, "{}", off.1);
    let text = wait_for(&r, "AUDIT_CONFIG_CHANGED");
    assert!(
        text.contains(r#""audit_category":"AUDIT_CONFIG_CHANGED""#),
        "{text}"
    );
    assert!(
        text.contains(r#""audit_request_effective_user":"admin""#),
        "{text}"
    );
}

// docs/specs/security-parity AC-41
#[test]
fn a_body_the_plugin_would_refuse_changes_nothing_and_a_patch_edits() {
    let r = rig();
    for body in [
        "nope",
        r#"{"bogus":1}"#,
        r#"{"audit":{"disabled_categories":["NOT_ONE"]}}"#,
    ] {
        assert_eq!(
            call(&r, ADMIN, "PUT", "/audit/config", Some(body)).0,
            400,
            "{body}"
        );
    }
    assert_eq!(
        r.store.meter().count(oss_blob::S3Op::Put),
        0,
        "nothing was stored"
    );
    let patch = |value: &str| {
        call(
            &r,
            ADMIN,
            "PATCH",
            "/audit",
            Some(&format!(
                r#"[{{"op":"replace","path":"/config/enabled","value":{value}}}]"#
            )),
        )
    };
    assert_eq!(patch("true").0, 200);
    let got: Value = serde_json::from_str(&call(&r, ADMIN, "GET", "/audit", None).1).expect("json");
    assert_eq!(got["config"]["enabled"], true);
    let again = patch("true");
    assert_eq!(
        again,
        (
            200,
            r#"{"status":"OK","message":"No updates required"}"#.to_owned()
        )
    );
}

// docs/specs/security-parity AC-43
#[test]
fn an_authorization_header_the_server_cannot_read_is_a_bad_header() {
    let r = rig();
    call(
        &r,
        ADMIN,
        "PUT",
        "/audit/config",
        Some(r#"{"enabled":true}"#),
    );
    let sent = call(&r, "raw:Digest abc", "GET", "/audit", None);
    assert_eq!(sent.0, 401);
    let text = wait_for(&r, "BAD_HEADERS");
    assert!(text.contains(r#""audit_category":"BAD_HEADERS""#), "{text}");
}

struct Fake(Mutex<Vec<(String, usize)>>);

impl DocSink for Fake {
    fn index(&self, index: &str, docs: &[Doc]) -> Result<Vec<DocResult>, HostError> {
        self.0
            .lock()
            .expect("lock")
            .push((index.to_owned(), docs.len()));
        Ok(docs
            .iter()
            .map(|_| DocResult {
                id: "x".to_owned(),
                status: 201,
            })
            .collect())
    }
}

// docs/specs/security-parity AC-42
#[test]
fn the_index_sink_is_off_by_default_and_writes_one_batch_a_window_when_on() {
    let r = rig();
    let sink = Arc::new(Fake(Mutex::new(Vec::new())));
    r.audit.attach_sink(Arc::clone(&sink) as Arc<dyn DocSink>);
    call(
        &r,
        ADMIN,
        "PUT",
        "/audit/config",
        Some(r#"{"enabled":true}"#),
    );
    for _ in 0..3 {
        call(&r, "nobody:wrong", "GET", "/audit", None);
    }
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        sink.0.lock().expect("lock").is_empty(),
        "off by default: no write"
    );
    r.runtime.apply(&settings(&[
        ("plugins.security.audit.type", "internal_opensearch"),
        ("plugins.security.audit.config.window_seconds", "10"),
    ]));
    // The three failed logins go together, so they land in one window unless one request
    // takes ten seconds longer than the first: the window opens at the first of them. The
    // window's own rule, that events waiting when it opens all go in it, is checked without a
    // clock by `events_waiting_when_a_window_opens_all_go_in_that_window`.
    std::thread::scope(|scope| {
        for _ in 0..3 {
            scope.spawn(|| call(&r, "nobody:wrong", "GET", "/audit", None));
        }
    });
    let until = Instant::now() + Duration::from_secs(30);
    while sink.0.lock().expect("lock").is_empty() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(100));
    }
    let calls = sink.0.lock().expect("lock").clone();
    assert_eq!(calls.len(), 1, "one batch for the window: {calls:?}");
    assert_eq!(calls[0].1, 3);
    assert!(calls[0].0.starts_with("security-auditlog-"));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        sink.0.lock().expect("lock").len(),
        1,
        "an idle node writes nothing more"
    );
}

fn listener_that_records() -> (std::net::SocketAddr, Arc<Mutex<Vec<String>>>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("binds");
    let addr = listener.local_addr().expect("addr");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&seen);
    std::thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            let mut buf = vec![0u8; 65_536];
            let mut got = Vec::new();
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            while let Ok(n) = stream.read(&mut buf) {
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..n]);
                if String::from_utf8_lossy(&got).contains("]") {
                    break;
                }
            }
            kept.lock()
                .expect("lock")
                .push(String::from_utf8_lossy(&got).into_owned());
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
        }
    });
    (addr, seen)
}

// docs/specs/security-parity AC-44
#[test]
fn the_webhook_posts_one_array_a_window_and_never_reaches_a_private_address_unasked() {
    let (addr, seen) = listener_that_records();
    let url = format!("http://{addr}/hook");
    let r = rig();
    // Security API reads (the polls below) would raise compliance events of
    // their own (docs/adr/0193); this test counts the failed logins alone.
    call(
        &r,
        ADMIN,
        "PUT",
        "/audit/config",
        Some(r#"{"enabled":true,"compliance":{"internal_config":false}}"#),
    );
    // Private reach is not allowed: the post is refused inside the name lookup.
    r.runtime.apply(&settings(&[
        ("plugins.security.audit.type", "webhook"),
        ("plugins.security.audit.config.webhook.url", url.as_str()),
        ("plugins.security.audit.config.webhook.allow_http", "true"),
        ("plugins.security.audit.config.window_seconds", "5"),
    ]));
    call(&r, "nobody:wrong", "GET", "/audit", None);
    let until = Instant::now() + Duration::from_secs(12);
    let mut failed = false;
    while Instant::now() < until && !failed {
        std::thread::sleep(Duration::from_millis(200));
        let stats: Value =
            serde_json::from_str(&call(&r, ADMIN, "GET", "/audit", None).1).expect("json");
        failed = stats["stats"]["webhook"]["failed"] == 1;
    }
    assert!(failed, "the refused address is counted as failed");
    assert!(
        seen.lock().expect("lock").is_empty(),
        "nothing reached the private address"
    );
    // The operator allows it: one array, one post.
    r.runtime.apply(&settings(&[
        ("plugins.security.audit.type", "webhook"),
        ("plugins.security.audit.config.webhook.url", url.as_str()),
        ("plugins.security.audit.config.webhook.allow_http", "true"),
        (
            "plugins.security.audit.config.webhook.allow_private",
            "true",
        ),
        ("plugins.security.audit.config.window_seconds", "5"),
    ]));
    call(&r, "nobody:wrong", "GET", "/audit", None);
    call(&r, "nobody:wrong", "GET", "/audit", None);
    // The two logins land in one window unless a flush falls between them, so
    // count across posts: every post is one array, and together they hold both.
    let failed_logins = |posts: &[String]| {
        posts
            .iter()
            .map(|p| p.matches("FAILED_LOGIN").count())
            .sum::<usize>()
    };
    let until = Instant::now() + Duration::from_secs(15);
    while failed_logins(&seen.lock().expect("lock")) < 2 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(100));
    }
    let posts = seen.lock().expect("lock").clone();
    assert!(!posts.is_empty() && posts.len() <= 2, "{posts:?}");
    for post in &posts {
        assert!(post.starts_with("POST /hook"), "{post}");
        let body = post.split("\r\n\r\n").nth(1).unwrap_or_default();
        assert!(
            body.trim_start().starts_with('['),
            "one array a post: {post}"
        );
    }
    assert_eq!(failed_logins(&posts), 2, "{posts:?}");
}
