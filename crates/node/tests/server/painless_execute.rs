//! docs/specs/painless-execute: `POST /_scripts/painless/_execute`.

use crate::support;

use std::net::TcpListener;
use std::sync::Arc;

use oss_blob::{BlobStore, Emulator};
use oss_mem::MemoryBudget;
use oss_node::script_route::{ScriptService, routes};
use oss_rest::{Router, Server};

/// Turns native compile on or off for a test and leaves it off, as the other
/// tests that switch it do.
struct Switch {
    _held: std::sync::MutexGuard<'static, ()>,
}

impl Switch {
    fn with(native: bool) -> Self {
        let held = support::PAINLESS.lock().unwrap_or_else(|e| e.into_inner());
        oss_reader::painless_switch::set_native_compile(native);
        Self { _held: held }
    }
}

impl Drop for Switch {
    fn drop(&mut self) {
        oss_reader::painless_switch::set_native_compile(false);
    }
}

fn rig() -> Server {
    let store = Arc::new(Emulator::new(1 << 28, 5));
    let blobs = store as Arc<dyn BlobStore>;
    let service = Arc::new(ScriptService::new(&blobs, "", 1 << 16).expect("service"));
    let router = routes(Router::new(), &service).expect("routes");
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let budget = MemoryBudget::new(&support::budget_config());
    Server::start(listener, support::server_config(), router, &budget).expect("starts")
}

fn run(server: &Server, body: &str) -> (u16, String) {
    let r = support::request(
        server.local_addr(),
        "POST",
        "/_scripts/painless/_execute",
        Some(body.as_bytes()),
    );
    (r.status, r.text())
}

// AC-1
#[test]
fn a_script_answers_its_value_as_text() {
    let _switch = Switch::with(true);
    let server = rig();
    for (body, want) in [
        (
            r#"{"script":{"source":"params.count / params.total","params":{"count":80,"total":1000}}}"#,
            "0",
        ),
        (
            r#"{"script":{"source":"params.count / (double) params.total","params":{"count":80,"total":1000}},"context":"painless_test"}"#,
            "0.08",
        ),
        (r#"{"script":{"source":"[1, 'a']"}}"#, "[1, a]"),
        (r#"{"script":{"source":"return null"}}"#, "null"),
    ] {
        let (status, text) = run(&server, body);
        assert_eq!(status, 200, "{body}: {text}");
        assert_eq!(text, format!(r#"{{"result":"{want}"}}"#), "{body}");
    }
}

// AC-2
#[test]
fn a_bad_script_is_a_script_exception_and_other_shapes_are_refused() {
    let _switch = Switch::with(true);
    let server = rig();
    let (status, text) = run(&server, r#"{"script":{"source":"1 +"}}"#);
    assert_eq!(status, 400, "{text}");
    assert!(text.contains("script_exception"), "{text}");
    assert!(text.contains("compile error"), "{text}");
    let (status, text) = run(
        &server,
        r#"{"script":{"source":"throw new IllegalStateException('boom')"}}"#,
    );
    assert_eq!(status, 400, "{text}");
    assert!(
        text.contains("runtime error") && text.contains("boom"),
        "{text}"
    );
    for (body, what) in [
        (
            r#"{"script":{"source":"true"},"context":"filter"}"#,
            "[filter] context",
        ),
        (
            r#"{"script":{"source":"1"},"context_setup":{}}"#,
            "[context_setup]",
        ),
        (r#"{"script":{"id":"x"}}"#, "stored script"),
    ] {
        let (status, text) = run(&server, body);
        assert_eq!(status, 501, "{body}: {text}");
        assert!(text.contains(what), "{body}: {text}");
    }
    for body in [
        r#"{"script":{"source":"1","lang":"mustache"}}"#,
        r#"{"context":"painless_test"}"#,
        r#"{"script":{"source":""}}"#,
        r#"{"script":{"source":"1"},"extra":1}"#,
        "[1]",
    ] {
        let (status, text) = run(&server, body);
        assert_eq!(status, 400, "{body}: {text}");
    }
}

// AC-3
#[test]
fn with_native_compile_off_it_is_refused() {
    let _switch = Switch::with(false);
    let server = rig();
    let (status, text) = run(&server, r#"{"script":{"source":"1"}}"#);
    assert_eq!(status, 501, "{text}");
    assert!(text.contains("native_compile"), "{text}");
}
