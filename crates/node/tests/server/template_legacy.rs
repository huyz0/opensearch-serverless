//! `PUT|DELETE|GET /_template` over the composable template set
//! (docs/specs/legacy-templates/SPEC.md).

#![allow(clippy::arithmetic_side_effects)] // ARITH: request counts in a test

use crate::support;

use std::net::TcpListener;
use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_mem::MemoryBudget;
use oss_node::template_route::{TemplateService, wired};
use oss_rest::{Router, Server};

const BUF: usize = 1 << 16;
const LOGS: &str = r#"{"index_patterns":["logs-*"],"order":3,"version":7,"settings":{"index":{"number_of_shards":"1"}},"mappings":{"properties":{"n":{"type":"integer"}}}}"#;

struct Rig {
    server: Server,
    store: Arc<Emulator>,
}

fn rig() -> Rig {
    let store = Arc::new(Emulator::new(1 << 28, 5));
    let blobs = Arc::clone(&store) as Arc<dyn BlobStore>;
    let service = Arc::new(TemplateService::new(&blobs, "", BUF).expect("service"));
    let router = wired(Router::new(), Some(service)).expect("routes");
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let budget = MemoryBudget::new(&support::budget_config());
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    Rig { server, store }
}

fn call(r: &Rig, method: &str, target: &str, body: Option<&str>) -> (u16, String) {
    let reply = support::request(
        r.server.local_addr(),
        method,
        target,
        body.map(str::as_bytes),
    );
    (
        reply.status,
        String::from_utf8_lossy(&reply.body).into_owned(),
    )
}

fn requests(r: &Rig) -> u64 {
    S3Op::ALL.iter().map(|op| r.store.meter().count(*op)).sum()
}

// AC-1
#[test]
fn a_legacy_template_is_stored_and_read_in_the_legacy_shape() {
    let r = rig();
    assert_eq!(call(&r, "GET", "/_template", None), (200, "{}".to_owned()));
    assert_eq!(call(&r, "GET", "/_template/logs", None).0, 404);
    assert_eq!(
        call(&r, "PUT", "/_template/logs", Some(LOGS)),
        (200, r#"{"acknowledged":true}"#.to_owned())
    );
    assert_eq!(call(&r, "HEAD", "/_template/logs", None).0, 200);
    assert_eq!(call(&r, "HEAD", "/_template/none", None).0, 404);
    let (status, body) = call(&r, "GET", "/_template/logs", None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body,
        r#"{"logs":{"order":3,"index_patterns":["logs-*"],"settings":{"index":{"number_of_shards":"1"}},"mappings":{"properties":{"n":{"type":"integer"}}},"aliases":{},"version":7}}"#
    );
    assert!(
        call(&r, "GET", "/_template/lo*", None)
            .1
            .contains("\"logs\"")
    );
    assert_eq!(
        call(&r, "GET", "/_template/zz*", None),
        (200, "{}".to_owned())
    );
    assert!(call(&r, "GET", "/_template", None).1.contains("\"logs\""));
}

// AC-3
#[test]
fn a_legacy_template_is_removed_and_a_bad_body_refused() {
    let r = rig();
    let old = r#"{"template":"beats-*"}"#;
    assert_eq!(call(&r, "POST", "/_template/beats", Some(old)).0, 200);
    assert!(
        call(&r, "GET", "/_template/beats", None)
            .1
            .contains("beats-*")
    );
    assert_eq!(
        call(&r, "PUT", "/_template/beats?create=true", Some(old)).0,
        400
    );
    assert_eq!(call(&r, "DELETE", "/_template/beats", None).0, 200);
    assert_eq!(call(&r, "DELETE", "/_template/beats", None).0, 404);
    assert_eq!(
        call(&r, "PUT", "/_template/a", Some(r#"{"order":1}"#)).0,
        400
    );
    let unknown = r#"{"index_patterns":["x"],"bogus":1}"#;
    assert_eq!(call(&r, "PUT", "/_template/a", Some(unknown)).0, 400);
    let aliases = r#"{"index_patterns":["x"],"aliases":{"a":{"filter":{"term":{"a":1}}}}}"#;
    assert_eq!(call(&r, "PUT", "/_template/a", Some(aliases)).0, 501);
    assert_eq!(call(&r, "PUT", "/_template/_x", Some(LOGS)).0, 501);
}

// AC-4
#[test]
fn a_legacy_template_is_not_a_composable_one() {
    let r = rig();
    call(&r, "PUT", "/_template/logs", Some(LOGS));
    let composable = call(&r, "GET", "/_index_template", None);
    assert!(!composable.1.contains("logs"), "{}", composable.1);
    assert_eq!(
        call(&r, "GET", "/_index_template/_legacy_logs", None).0,
        501
    );
    let cat = call(&r, "GET", "/_cat/templates", None).1;
    assert!(
        cat.contains("logs") && cat.contains("logs-*") && cat.contains('3'),
        "{cat}"
    );
}

// AC-5
#[test]
fn a_legacy_put_makes_the_requests_a_composable_put_makes() {
    let spent = |target: &str, body: &str| {
        let r = rig();
        let before = requests(&r);
        assert_eq!(call(&r, "PUT", target, Some(body)).0, 200);
        requests(&r) - before
    };
    assert_eq!(
        spent("/_template/logs", LOGS),
        spent("/_index_template/logs", r#"{"index_patterns":["logs-*"]}"#)
    );
}
