//! SQL/PPL name permission and tenancy come from the same held policy.

use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use oss_blob::{BlobStore, S3Op};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::security_auth::{AuthGuard, Authenticator};
use oss_node::security_authz::RouteAuthorizer;
use oss_node::sql_route::{NameGuard, SqlBackend, SqlFailure, SqlLimits, SqlService, routes};
use oss_rest::{Authorization, Authorizer, Denial, Router, Server};
use serde_json::{Value, json};

use crate::security_authn::{ADMIN, API, call, make_user, rig};
use crate::support;

const USER: &str = "u:Zz9!longEnough";
const UNRESTRICTED: &str = r#"{"index_permissions":[{"index_patterns":["docs*"],"allowed_actions":["indices:data/read/search"]}]}"#;
const DLS_ONLY: &str = r#"{"index_permissions":[{"index_patterns":["docs*"],"allowed_actions":["indices:data/read/search"],"dls":"{\"term\":{\"owner\":\"u\"}}"}]}"#;

#[derive(Default)]
struct Counted {
    mappings: AtomicU64,
    searches: AtomicU64,
}

impl SqlBackend for Counted {
    fn mapping(&self, _: &str) -> Result<Value, SqlFailure> {
        self.mappings.fetch_add(1, Ordering::SeqCst);
        Ok(json!({"properties":{"n":{"type":"integer"}}}))
    }

    fn search(&self, _: &[String], _: &Value) -> Result<Vec<u8>, SqlFailure> {
        self.searches.fetch_add(1, Ordering::SeqCst);
        Ok(br#"{"hits":{"total":{"value":1,"relation":"eq"},"hits":[{"_id":"1","_source":{"n":7}}]}}"#.to_vec())
    }
}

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

// docs/specs/security-action-scopes AC-7
#[test]
fn sql_names_do_not_combine_an_old_tenant_with_later_index_permissions() {
    for path in ["/_plugins/_sql", "/_plugins/_sql/_explain"] {
        for initial in ["{}", DLS_ONLY] {
            recheck(path, "SELECT n FROM docs", initial);
        }
    }
}

#[test]
fn ppl_names_do_not_combine_an_old_tenant_with_later_index_permissions() {
    for path in ["/_plugins/_ppl", "/_plugins/_ppl/_explain"] {
        for initial in ["{}", DLS_ONLY] {
            recheck(path, "source=docs | fields n", initial);
        }
    }
}

fn recheck(path: &str, query: &str, initial: &str) {
    let r = rig();
    make_user(&r, "u", "Zz9!longEnough");
    for (name, body) in [
        ("roles/index-reader", initial),
        (
            "roles/tenant-writer",
            r#"{"tenant_permissions":[{"tenant_patterns":["global_tenant"],"allowed_actions":["kibana_all_write"]}]}"#,
        ),
        ("rolesmapping/index-reader", r#"{"users":["u"]}"#),
        ("rolesmapping/tenant-writer", r#"{"users":["u"]}"#),
    ] {
        let reply = call(&r, Some(ADMIN), "PUT", &format!("{API}/{name}"), Some(body));
        assert_eq!(reply.0, 201, "{reply:?}");
    }
    r.state.config().expect("prime policy");
    let backend = Arc::new(Counted::default());
    let service = Arc::new(SqlService::new(
        Arc::clone(&backend) as Arc<dyn SqlBackend>,
        Arc::new(NameGuard::new(Arc::clone(&r.state))),
        SqlLimits {
            enabled: true,
            ppl_enabled: true,
            size_limit: 200,
            max_request_bytes: 4096,
            max_buckets: 1000,
        },
    ));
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
            // The body route passed, but the SQL/PPL name guard has not run.
            // Revoke tenancy before granting the unrestricted index action.
            for (name, body) in [
                ("roles/tenant-writer", "{}"),
                ("roles/index-reader", UNRESTRICTED),
            ] {
                let changed = support::request_as(
                    management,
                    "PUT",
                    &format!("{API}/{name}"),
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
    let router = routes(Router::new(), &service)
        .expect("routes")
        .with_guard(Arc::new(AuthGuard(Arc::new(auth), None)))
        .with_authorizer(Arc::new(authorizer));
    let budget = MemoryBudget::new(
        &BudgetConfig::new(128 << 20)
            .with_pool(Pool::RequestBodies, 64 << 20)
            .expect("pool"),
    );
    let server = Server::start(
        TcpListener::bind("127.0.0.1:0").expect("listener"),
        support::server_config(),
        router,
        &budget,
    )
    .expect("server");
    let body = json!({"query":query}).to_string();
    let selected = || {
        support::request_with(
            server.local_addr(),
            "POST",
            path,
            Some(body.as_bytes()),
            Some(USER),
            &[("securitytenant", "global")],
        )
    };
    assert_eq!(
        selected().status,
        403,
        "initial SQL name permission is absent"
    );
    assert_eq!(backend.mappings.load(Ordering::SeqCst), 0);
    assert_eq!(backend.searches.load(Ordering::SeqCst), 0);
    armed.store(true, Ordering::SeqCst);
    let denied = selected();
    assert_eq!(denied.status, 403, "{}", denied.text());
    let error: Value = serde_json::from_str(&denied.text()).expect("json error");
    assert_eq!(error["error"]["type"], "security_exception");
    assert_eq!(backend.mappings.load(Ordering::SeqCst), 0);
    assert_eq!(backend.searches.load(Ordering::SeqCst), 0);
    let after_update = checkpoint
        .lock()
        .expect("checkpoint")
        .take()
        .expect("update ran after body-route authorization");
    let meter = r.store.meter();
    assert_eq!(
        (meter.total(), meter.bytes_read(), meter.bytes_written()),
        after_update,
        "SQL/PPL tenancy rechecking adds no warm store requests or bytes"
    );
    let ordinary = support::request_as(
        server.local_addr(),
        "POST",
        path,
        Some(body.as_bytes()),
        Some(USER),
    );
    assert_eq!(ordinary.status, 200, "{}", ordinary.text());
    let got: Value = serde_json::from_str(&ordinary.text()).expect("json answer");
    assert_eq!(backend.mappings.load(Ordering::SeqCst), 1);
    if path.ends_with("/_explain") {
        assert!(got["root"].is_object());
        assert_eq!(backend.searches.load(Ordering::SeqCst), 0);
    } else {
        assert_eq!(got["datarows"], json!([[7]]));
        assert_eq!(backend.searches.load(Ordering::SeqCst), 1);
    }
    assert_eq!(meter.count(S3Op::List), 0);
}
