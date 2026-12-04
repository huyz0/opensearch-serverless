//! A read scope checks tenancy against the same policy that selects its filter.

use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use oss_blob::{BlobStore, S3Op};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::search::scope::ReadScope;
use oss_node::security_auth::{AuthGuard, Authenticator};
use oss_node::security_authz::RouteAuthorizer;
use oss_node::security_scope::SecurityScope;
use oss_rest::{Authorization, Authorizer, Denial, Method, Request, Response, Router, Server};

use crate::security_authn::{ADMIN, API, call, make_user, rig};
use crate::support;

const USER: &str = "u:Zz9!longEnough";
const SEARCH: &str = "indices:data/read/search";
const UNRESTRICTED: &str = r#"{"index_permissions":[{"index_patterns":["docs*"],"allowed_actions":["indices:data/read/search"]}]}"#;

struct ChangeAfterAuthorization {
    authorizer: RouteAuthorizer,
    armed: Arc<AtomicBool>,
    change: Box<dyn Fn() + Send + Sync>,
}

impl Authorizer for ChangeAfterAuthorization {
    fn authorize(&self, request: &Authorization<'_>) -> Option<Denial> {
        let denied = self.authorizer.authorize(request);
        if denied.is_none() && self.armed.swap(false, Ordering::SeqCst) {
            (self.change)();
        }
        denied
    }
}

// docs/specs/security-action-scopes AC-6
#[test]
fn a_tenant_removed_after_authorization_cannot_borrow_a_broader_read_scope() {
    let r = rig();
    make_user(&r, "u", "Zz9!longEnough");
    for (path, body) in [
        (
            "roles/index-reader",
            r#"{"index_permissions":[{"index_patterns":["docs*"],"allowed_actions":["indices:data/read/search"],"dls":"{\"term\":{\"owner\":\"u\"}}"}]}"#,
        ),
        (
            "roles/tenant-reader",
            r#"{"tenant_permissions":[{"tenant_patterns":["global_tenant"],"allowed_actions":["kibana_all_read"]}]}"#,
        ),
        ("rolesmapping/index-reader", r#"{"users":["u"]}"#),
        ("rolesmapping/tenant-reader", r#"{"users":["u"]}"#),
    ] {
        let reply = call(&r, Some(ADMIN), "PUT", &format!("{API}/{path}"), Some(body));
        assert_eq!(reply.0, 201, "{reply:?}");
    }
    r.state.config().expect("prime policy");

    let executed = Arc::new(AtomicU64::new(0));
    let count = Arc::clone(&executed);
    let scope = SecurityScope::with_salt(Arc::clone(&r.state), "test-salt");
    let router = Router::new()
        .route(
            Method::Get,
            "/{index}/_search",
            &[],
            move |request: &mut Request<'_>, response: &mut Response<'_>| {
                let view = scope.scope(request, SEARCH)?;
                // This stands for execution under the returned view. A tenant
                // refusal must happen before the view can be used at all.
                count.fetch_add(1, Ordering::SeqCst);
                let restricted = view.as_ref().is_some_and(|view| view.query.is_some());
                response.send(
                    200,
                    oss_rest::JSON,
                    if restricted {
                        br#"{"restricted":true}"#
                    } else {
                        br#"{"restricted":false}"#
                    },
                )
            },
        )
        .expect("route");
    let armed = Arc::new(AtomicBool::new(false));
    let checkpoint = Arc::new(Mutex::new(None));
    let recorded = Arc::clone(&checkpoint);
    let state = Arc::clone(&r.state);
    let store = Arc::clone(&r.store);
    let management = r.server.local_addr();
    let authorizer = ChangeAfterAuthorization {
        authorizer: RouteAuthorizer::new(Arc::clone(&r.state)),
        armed: Arc::clone(&armed),
        change: Box::new(move || {
            // The real route authorizer already allowed the filtered read.
            // Remove tenancy first: no intermediate policy may combine a
            // global grant with unrestricted index access.
            for (path, body) in [
                ("roles/tenant-reader", "{}"),
                ("roles/index-reader", UNRESTRICTED),
            ] {
                let changed = support::request_as(
                    management,
                    "PUT",
                    &format!("{API}/{path}"),
                    Some(body.as_bytes()),
                    Some(ADMIN),
                );
                assert_eq!(changed.status, 200, "{}", changed.text());
            }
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
            "GET",
            "/docs/_search",
            None,
            Some(USER),
            &[("securitytenant", "global")],
        )
    };

    let before = selected();
    assert_eq!(before.status, 200, "{}", before.text());
    assert_eq!(before.text(), r#"{"restricted":true}"#);
    let before_executed = executed.load(Ordering::SeqCst);
    assert_eq!(before_executed, 1);
    armed.store(true, Ordering::SeqCst);
    let denied = selected();
    assert_eq!(denied.status, 403, "{}", denied.text());
    assert_eq!(
        executed.load(Ordering::SeqCst),
        before_executed,
        "the read view was not executed"
    );
    let after_update = checkpoint
        .lock()
        .expect("checkpoint")
        .take()
        .expect("update ran after authorization");
    let meter = r.store.meter();
    assert_eq!(
        (meter.total(), meter.bytes_read(), meter.bytes_written()),
        after_update,
        "rechecking scope tenancy adds no warm store requests or bytes"
    );
    assert_eq!(selected().status, 403, "the new guard also refuses tenancy");
    let ordinary = support::request_as(
        server.local_addr(),
        "GET",
        "/docs/_search",
        None,
        Some(USER),
    );
    assert_eq!(ordinary.status, 200, "{}", ordinary.text());
    assert_eq!(ordinary.text(), r#"{"restricted":false}"#);
    assert_eq!(
        executed.load(Ordering::SeqCst),
        before_executed.saturating_add(1)
    );
    assert_eq!(meter.count(S3Op::List), 0);
}
