//! Request-stage policy changes against the real multi-get handler.

#[path = "security_mget_test_rig.rs"]
mod rig;
use oss_blob::{BlobStore, S3Op};
use rig::*;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[test]
fn complementary_alias_and_target_grants_from_two_snapshots_never_combine() {
    let r = Rig::new(&["view"], false, true);
    let addr = r.management.local_addr();
    let state = Arc::clone(&r.state);
    r.on_resolution(move || {
        put(addr, &format!("{API}/roles/r"), &role(&["docs"], false));
        state.config().expect("new snapshot");
    });
    let (status, body) = r.get(false);
    assert_eq!(status, 403, "{body}");
    assert!(body.get("docs").is_none());
}

#[test]
fn a_selected_tenant_removed_during_resolution_cannot_reach_a_document() {
    let r = Rig::new(&["view", "docs"], true, true);
    let addr = r.management.local_addr();
    let state = Arc::clone(&r.state);
    r.on_resolution(move || {
        put(
            addr,
            &format!("{API}/roles/r"),
            &role(&["view", "docs"], false),
        );
        state.config().expect("new snapshot");
    });
    let (status, body) = r.get(true);
    assert_eq!(status, 403, "{body}");
    assert!(body.get("docs").is_none());
}

#[test]
fn a_read_only_global_selection_allows_multi_get() {
    let r = Rig::new(&["view", "docs"], true, true);
    let (status, body) = r.get(true);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["docs"][0]["_source"]["n"], 1);
}

#[test]
fn a_resolved_alias_cannot_redirect_a_later_fetch_to_an_unchecked_target() {
    let r = Rig::new(&["view", "docs"], false, true);
    let retarget = Arc::clone(&r.retarget);
    r.on_resolution(move || retarget.store(true, Ordering::SeqCst));
    let (status, body) = r.get(false);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["docs"][0]["_index"], "docs");
    assert_eq!(body["docs"][0]["_source"]["n"], 1);
    assert_eq!(r.get(false).0, 403);
}

#[test]
fn an_unavailable_locally_revoked_snapshot_is_not_an_unfiltered_fallback() {
    let r = Rig::new(&["view", "docs"], false, true);
    let addr = r.management.local_addr();
    let store = Arc::clone(&r.store);
    r.on_resolution(move || {
        put(
            addr,
            &format!("{API}/roles/r"),
            &role(&["view", "docs"], false),
        );
        store.fail_next(S3Op::Get, 1);
    });
    let (status, body) = r.get(false);
    assert_eq!(status, 503, "{body}");
    assert!(body.get("docs").is_none());
}

#[test]
fn a_missing_body_authorizer_refuses_an_identity_but_security_off_http_still_works() {
    let r = Rig::new(&["docs"], false, false);
    let body = json!({"ids":["1"]});
    assert_eq!(
        request(
            r.secured.local_addr(),
            Some(USER),
            "/docs/_mget",
            &body,
            false
        )
        .0,
        403
    );
    let (status, got) = request(r.data.addr(), None, "/docs/_mget", &body, false);
    assert_eq!(status, 200, "{got}");
    assert_eq!(got["docs"][0]["_source"]["n"], 1);
}

#[test]
fn token_backend_roles_reach_multi_get_authorization() {
    let r = Rig::new(&["docs"], false, true);
    let tokens: Value =
        serde_json::from_str(include_str!("../../../fixtures/security-jwt/tokens.json"))
            .expect("tokens");
    let token = format!(
        "raw:Bearer {}",
        tokens["valid"]["HS256"].as_str().expect("token")
    );
    let body = json!({"ids":["1"]});
    let (status, got) = request(
        r.secured.local_addr(),
        Some(&token),
        "/docs/_mget",
        &body,
        false,
    );
    assert_eq!(status, 200, "{got}");
    assert_eq!(got["docs"][0]["_source"]["n"], 1);
    put(
        r.management.local_addr(),
        &format!("{API}/rolesmapping/r"),
        &json!({"users":["u"]}),
    );
    assert_eq!(
        request(
            r.secured.local_addr(),
            Some(&token),
            "/docs/_mget",
            &body,
            false
        )
        .0,
        403
    );
}

#[test]
fn warm_direct_and_alias_batches_add_no_store_requests_or_bytes() {
    let r = Rig::new(&["view", "docs"], false, true);
    assert_eq!(r.get(false).0, 200);
    let before = S3Op::ALL.map(|op| r.store.meter().count(op));
    let bytes = (
        r.store.meter().bytes_read(),
        r.store.meter().bytes_written(),
    );
    for name in ["docs", "view"] {
        for count in [1, 100] {
            let body = json!({"ids":vec!["1"; count]});
            let (status, got) = request(
                r.secured.local_addr(),
                Some(USER),
                &format!("/{name}/_mget"),
                &body,
                false,
            );
            assert_eq!(status, 200, "{got}");
            let docs = got["docs"].as_array().expect("documents");
            assert_eq!(docs.len(), count);
            assert!(docs.iter().all(|doc| doc["_source"]["n"] == 1));
        }
    }
    assert_eq!(S3Op::ALL.map(|op| r.store.meter().count(op)), before);
    assert_eq!(
        (
            r.store.meter().bytes_read(),
            r.store.meter().bytes_written()
        ),
        bytes
    );
}

#[test]
fn the_maximum_batch_reserves_scratch_before_allocation_and_releases_it() {
    let r = Rig::new(&["docs"], false, true);
    let body = json!({"ids":vec!["missing"; 10_000]});
    let available = r.budget.available(oss_mem::Pool::RequestBodies);
    // The 100 KiB body and its final read chunk fit; 320,000 bytes of scratch does not.
    let held = r
        .budget
        .try_reserve(
            oss_mem::Pool::RequestBodies,
            available.checked_sub(256 << 10).expect("room"),
        )
        .expect("pressure");
    let before = r.budget.in_use(oss_mem::Pool::RequestBodies);
    let (status, error) = request(
        r.secured.local_addr(),
        Some(USER),
        "/docs/_mget?_source=false",
        &body,
        false,
    );
    assert_eq!(status, 429, "{error}");
    assert_eq!(error["error"]["type"], "circuit_breaking_exception");
    assert_eq!(r.budget.in_use(oss_mem::Pool::RequestBodies), before);
    drop(held);
    let before = r.budget.in_use(oss_mem::Pool::RequestBodies);
    let (status, got) = request(
        r.secured.local_addr(),
        Some(USER),
        "/docs/_mget?_source=false",
        &body,
        false,
    );
    assert_eq!(status, 200, "{got}");
    assert_eq!(got["docs"].as_array().expect("documents").len(), 10_000);
    assert_eq!(r.budget.in_use(oss_mem::Pool::RequestBodies), before);
}

// Exercise the resolution fallback itself with real authenticated requests,
// including a caller which has not performed the initial name check.
#[test]
fn the_resolution_fallback_refuses_identity_without_policy_and_keeps_security_off() {
    struct Fallback(Arc<crate::get_route::GetService>);
    impl crate::get_route::MultiGetAuthorizer for Fallback {
        fn authorize(
            &self,
            req: &oss_rest::Request<'_>,
            _: &[&str],
        ) -> Result<(), oss_rest::RestError> {
            self.0.authorize_mget_resolution_error(req)
        }
        fn unresolved(&self, _: &oss_rest::Request<'_>) -> oss_rest::RestError {
            oss_rest::RestError::simple(501, "fixture unresolved")
        }
    }
    let r = Rig::new(&["docs"], false, true);
    let empty = Arc::new(crate::get_route::GetService::new(Arc::clone(&r.data.role)));
    let service = Arc::new(crate::get_route::GetService::new(Arc::clone(&r.data.role)));
    assert!(service.set_mget_authorizer(Arc::new(Fallback(empty))));
    for authenticated in [true, false] {
        let mut router = crate::get_route::routes(oss_rest::Router::new(), Arc::clone(&service))
            .expect("routes");
        if authenticated {
            let auth = crate::security_auth::Authenticator::new(
                Arc::clone(&r.state),
                Arc::new(|| 1_800_000_000_000),
            );
            router = router.with_guard(Arc::new(crate::security_auth::AuthGuard(
                Arc::new(auth),
                None,
            )));
        }
        let server = oss_rest::Server::start(
            std::net::TcpListener::bind("127.0.0.1:0").expect("listener"),
            oss_rest::ServerConfig {
                workers: 1,
                body_buffers: 1,
                max_connections: 2,
                ..Default::default()
            },
            router,
            &r.budget,
        )
        .expect("server");
        let (status, body) = request(
            server.local_addr(),
            authenticated.then_some(USER),
            "/docs/_mget",
            &json!({"ids":["1"]}),
            false,
        );
        assert_eq!(status, if authenticated { 403 } else { 200 }, "{body}");
        if !authenticated {
            assert_eq!(body["docs"][0]["_source"]["n"], 1);
        }
    }
}

#[test]
fn policy_unavailability_is_not_a_missing_privileges_audit_event() {
    use crate::security_audit::{Audit, Event};
    use crate::security_setting::{AuditSettings, Category};
    use std::io::Write;
    use std::sync::Mutex;
    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let mut sink = self.0.lock().expect("sink");
            assert!(
                sink.len()
                    .checked_add(bytes.len())
                    .is_some_and(|n| n <= 8192)
            );
            sink.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    // ALLOC: at most two small events, capped at 8 KiB in Capture::write.
    let captured = Arc::new(Mutex::new(Vec::new()));
    let audit = Audit::start(
        AuditSettings::default(),
        Some(Box::new(Capture(Arc::clone(&captured)))),
        Box::new(|| 0),
    )
    .expect("audit");
    assert!(audit.enabled(Category::MissingPrivileges));
    let r = Rig::with_audit(&["view", "docs"], false, true, Arc::clone(&audit));
    let addr = r.management.local_addr();
    let store = Arc::clone(&r.store);
    r.on_resolution(move || {
        put(
            addr,
            &format!("{API}/roles/r"),
            &role(&["view", "docs"], false),
        );
        store.fail_next(S3Op::Get, 1);
    });
    assert_eq!(r.get(false).0, 503);
    // A sentinel drains all preceding queue entries without an idle-time guess.
    audit.record(&Event {
        category: Category::MissingPrivileges,
        user: Some("sentinel"),
        roles: None,
        method: "GET",
        path: "/sentinel",
        pattern: None,
        status: Some(403),
        source: None,
        remote: None,
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    loop {
        let bytes = captured.lock().expect("sink").clone();
        let text = std::str::from_utf8(&bytes).expect("audit utf8");
        let events: Vec<Value> = text
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        if events
            .iter()
            .any(|event| event["audit_rest_request_path"] == "/sentinel")
        {
            assert_eq!(events.len(), 1, "{text}");
            assert_eq!(events[0]["audit_request_status"], 403);
            break;
        }
        assert!(std::time::Instant::now() < deadline, "audit deadline");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

// docs/specs/ebs-own-reopen AC-7
#[test]
fn a_name_the_store_could_not_look_up_is_a_503_item_never_a_refusal() {
    let r = Rig::new(&["view", "docs", "down"], false, true);
    let (status, body) = request(
        r.secured.local_addr(),
        Some(USER),
        "/_mget",
        &json!({"docs":[{"_index":"down","_id":"1"},{"_index":"view","_id":"1"}]}),
        false,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["docs"][0]["error"]["type"], "store_unavailable_exception",
        "{body}"
    );
    assert_eq!(body["docs"][1]["_source"]["n"], 1, "{body}");
}
