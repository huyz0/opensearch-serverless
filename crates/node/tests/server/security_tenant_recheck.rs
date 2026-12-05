//! A tenant revoked after admission cannot be recovered as an unrestricted request.

use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use oss_blob::{BlobStore, S3Op};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::security_auth::{AuthGuard, Authenticator};
use oss_node::security_authz::RouteAuthorizer;
use oss_rest::{Authorization, Authorizer, Denial, Method, Request, Response, Router, Server};

use crate::security_authn::{ADMIN, API, call, make_user, rig};
use crate::support;

const USER: &str = "u:Zz9!longEnough";

struct RevokeBeforeAuthorization {
    authorizer: RouteAuthorizer,
    armed: Arc<AtomicBool>,
    revoke: Box<dyn Fn() + Send + Sync>,
}

impl Authorizer for RevokeBeforeAuthorization {
    fn authorize(&self, request: &Authorization<'_>) -> Option<Denial> {
        if self.armed.swap(false, Ordering::SeqCst) {
            (self.revoke)();
        }
        self.authorizer.authorize(request)
    }
}

// docs/specs/security-tenant-refusals AC-2, AC-3, AC-4, AC-5
#[test]
fn a_global_grant_removed_after_admission_cannot_authorize_an_index_write() {
    recheck(Method::Put, "/{index}/_doc/{id}", "/docs/_doc/1", 201);
}

#[test]
fn a_global_grant_removed_after_admission_cannot_authorize_an_open_route() {
    recheck(
        Method::Get,
        "/_plugins/_security/authinfo",
        "/_plugins/_security/authinfo",
        200,
    );
}

fn recheck(method: Method, pattern: &'static str, target: &str, success: u16) {
    let r = rig();
    make_user(&r, "u", "Zz9!longEnough");
    for (path, body) in [
        (
            "roles/index-writer",
            r#"{"index_permissions":[{"index_patterns":["docs*"],"allowed_actions":["indices:data/write/index"]}]}"#,
        ),
        (
            "roles/tenant-reader",
            r#"{"tenant_permissions":[{"tenant_patterns":["global_tenant"],"allowed_actions":["kibana_all_read"]}]}"#,
        ),
        ("rolesmapping/index-writer", r#"{"users":["u"]}"#),
        ("rolesmapping/tenant-reader", r#"{"users":["u"]}"#),
    ] {
        let reply = call(&r, Some(ADMIN), "PUT", &format!("{API}/{path}"), Some(body));
        assert_eq!(reply.0, 201, "{reply:?}");
    }
    r.state.config().expect("prime policy");

    let hits = Arc::new(AtomicU64::new(0));
    let hit = Arc::clone(&hits);
    let router = Router::new()
        .route(
            method,
            pattern,
            &[],
            move |_: &mut Request<'_>, response: &mut Response<'_>| {
                hit.fetch_add(1, Ordering::SeqCst);
                response.send(success, oss_rest::JSON, b"{}")
            },
        )
        .expect("route");
    let armed = Arc::new(AtomicBool::new(false));
    let checkpoint = Arc::new(Mutex::new(None));
    let recorded = Arc::clone(&checkpoint);
    let state = Arc::clone(&r.state);
    let store = Arc::clone(&r.store);
    let management = r.server.local_addr();
    let authorizer = RevokeBeforeAuthorization {
        authorizer: RouteAuthorizer::new(Arc::clone(&r.state)),
        armed: Arc::clone(&armed),
        revoke: Box::new(move || {
            // The real guard already admitted the request. Commit only the
            // tenant-grant removal through the management API, retaining
            // the separate index permission, before the real authorizer runs.
            let changed = support::request_as(
                management,
                "PUT",
                &format!("{API}/roles/tenant-reader"),
                Some(b"{}"),
                Some(ADMIN),
            );
            assert_eq!(changed.status, 200, "{}", changed.text());
            state.config().expect("warm the new policy snapshot");
            let meter = store.meter();
            *recorded.lock().expect("checkpoint") =
                Some((meter.total(), meter.bytes_read(), meter.bytes_written()));
        }),
    };
    let auth = Authenticator::new(Arc::clone(&r.state), Arc::clone(&r.clock));
    let router = router
        .with_guard(Arc::new(AuthGuard(Arc::new(auth), None)))
        .with_authorizer(Arc::new(authorizer));
    let budget = MemoryBudget::new(
        &BudgetConfig::new(128 << 20)
            .with_pool(Pool::RequestBodies, 64 << 20)
            .expect("pool"),
    );
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("server");
    let selected = || {
        support::request_with(
            server.local_addr(),
            method.as_str(),
            target,
            None,
            Some(USER),
            &[("securitytenant", "global")],
        )
    };

    let before = selected();
    assert_eq!(
        before.status,
        if method == Method::Put { 403 } else { success },
        "{}",
        before.text()
    );
    let before_hits = hits.load(Ordering::SeqCst);
    armed.store(true, Ordering::SeqCst);
    let denied = selected();
    assert_eq!(denied.status, 403, "{}", denied.text());
    assert_eq!(denied.text(), "Forbidden");
    assert_eq!(
        hits.load(Ordering::SeqCst),
        before_hits,
        "handler did not run"
    );
    let after_update = checkpoint
        .lock()
        .expect("checkpoint")
        .take()
        .expect("update ran");
    let meter = r.store.meter();
    assert_eq!(
        (meter.total(), meter.bytes_read(), meter.bytes_written()),
        after_update,
        "rechecking a warm policy adds no store requests or bytes"
    );
    assert_eq!(
        selected().status,
        403,
        "the new guard also refuses the tenant"
    );
    let without_tenant = support::request_as(
        server.local_addr(),
        method.as_str(),
        target,
        None,
        Some(USER),
    );
    assert_eq!(without_tenant.status, success, "{}", without_tenant.text());
    assert_eq!(meter.count(S3Op::List), 0);
}
