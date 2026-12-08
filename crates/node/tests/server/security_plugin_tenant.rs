//! Principal-only plugin calls refuse unsupported REST tenant selection.

use std::collections::HashMap;
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use oss_blob::{BlobStore, S3Op};
use oss_coordinator::security::Who;
use oss_ext::CallError;
use oss_ext::host::{Backend, Host, NoBackend};
use oss_ext::native::NativeInstance;
use oss_ext::rest::RestResponse;
use oss_ext::search::SearchBackend;
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::plugins::{NodeSearch, WholeIndexGuard, install};
use oss_node::security_auth::{AuthGuard, Authenticator};
use oss_node::security_authz::RouteAuthorizer;
use oss_node::security_tenant;
use oss_node::sql_route::{SqlBackend, SqlFailure, SqlGuard};
use oss_rest::{
    Admission, Authorization, Authorizer, Denial, Guard, Identity, RequestedTenant, Router, Server,
    Verdict,
};
use serde_json::{Value, json};

use crate::security_authn::{ADMIN, API, call, make_user, rig};
use crate::support;

const USER: &str = "u:Zz9!longEnough";
const PATH: &str = "/_plugins/selected/go";
const SEARCH: &str = "indices:data/read/search";
const MANIFEST: &str = r#"{"plugin":{"id":"selected","version":"1.0.0","api":"1.0"},
"points":[{"name":"rest","version":1}],
"routes":[{"method":"GET","path":"/_plugins/selected/go","action":"go"}],
"capabilities":["search"],"budget":{"state_ops":0,"searches":1,"egress":0}}"#;

struct SearchPlugin(Arc<AtomicUsize>);

impl NativeInstance for SearchPlugin {
    fn manifest(&self) -> Vec<u8> {
        MANIFEST.as_bytes().to_vec()
    }

    fn call(&self, _: &str, _: &[u8], _: usize) -> Result<Vec<u8>, CallError> {
        Err(CallError::malformed_because("needs a host"))
    }

    fn call_host(
        &self,
        _: &str,
        _: &[u8],
        _: usize,
        host: &dyn Host,
    ) -> Result<Vec<u8>, CallError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let body = host
            .call("search", &oss_ext::job::encode_submit("docs", b"{}"), 4096)
            .map_err(|_| CallError::malformed_because("search denied"))?;
        Ok(RestResponse {
            status: 200,
            headers: vec![],
            body,
        }
        .encode())
    }
}

struct SearchCount(Arc<AtomicUsize>);

impl SqlBackend for SearchCount {
    fn mapping(&self, _: &str) -> Result<Value, SqlFailure> {
        panic!("a host search does not read mappings")
    }

    fn search(&self, _: &[String], _: &Value) -> Result<Vec<u8>, SqlFailure> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(br#"{"hits":{"hits":[]}}"#.to_vec())
    }
}

struct ChangeAfterAuthorization {
    authorizer: RouteAuthorizer,
    armed: AtomicBool,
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

// docs/specs/plugin-rest-context-refusals AC-1, AC-2, AC-3
#[test]
fn selected_plugin_requests_cannot_combine_tenant_and_index_snapshots() {
    let r = rig();
    make_user(&r, "u", "Zz9!longEnough");
    for (path, body) in [
        (
            "roles/broad",
            r#"{"cluster_permissions":["*"],"index_permissions":[{"index_patterns":["*"],"allowed_actions":["*"]}]}"#,
        ),
        (
            "roles/global",
            r#"{"tenant_permissions":[{"tenant_patterns":["global_tenant"],"allowed_actions":["kibana_all_write"]}]}"#,
        ),
        (
            "roles/hidden",
            r#"{"index_permissions":[{"index_patterns":["docs*"],"allowed_actions":["read"],"masked_fields":["secret"]}]}"#,
        ),
        ("rolesmapping/broad", r#"{"users":["u"]}"#),
        ("rolesmapping/global", r#"{"users":["u"]}"#),
        ("rolesmapping/hidden", r#"{"users":["u"]}"#),
    ] {
        let made = call(&r, Some(ADMIN), "PUT", &format!("{API}/{path}"), Some(body));
        assert_eq!(made.0, 201, "{made:?}");
    }
    let initial = r.state.config().expect("warm B");
    assert!(initial.all_access(Who::stored("u")));
    assert!(
        initial
            .index_scope(Who::stored("u"), SEARCH, &["docs"])
            .is_none()
    );
    assert!(
        security_tenant::access(
            &initial,
            Who::stored("u"),
            RequestedTenant::Named("global"),
            security_tenant::View::OFF,
        )
        .is_ok()
    );
    let guard = Arc::new(WholeIndexGuard::new(Arc::clone(&r.state)));
    let identity = Identity::stored("u".into());
    assert!(
        guard
            .allow(Some(&identity), RequestedTenant::Absent, SEARCH, &["docs"])
            .is_err()
    );

    let callbacks = Arc::new(AtomicUsize::new(0));
    let searches = Arc::new(AtomicUsize::new(0));
    let linked: HashMap<String, Arc<dyn NativeInstance>> = HashMap::from([(
        "selected".to_owned(),
        Arc::new(SearchPlugin(Arc::clone(&callbacks))) as Arc<dyn NativeInstance>,
    )]);
    let backend: Arc<dyn Backend> = Arc::new(SearchBackend::new(
        Arc::new(NodeSearch::new(
            Arc::new(SearchCount(Arc::clone(&searches))),
            guard,
        )),
        Arc::new(NoBackend),
    ));
    let bus = oss_node::lifecycle_bus::Bus::default();
    let router = install(
        Router::new(),
        r#"{"plugins":[{"id":"selected","tier":"native","grants":["search"]}]}"#,
        &linked,
        &backend,
        || 0,
        &bus,
    )
    .expect("install");
    let checkpoint = Arc::new(Mutex::new(None));
    let recorded = Arc::clone(&checkpoint);
    let state = Arc::clone(&r.state);
    let store = Arc::clone(&r.store);
    let management = r.server.local_addr();
    let authorizer = ChangeAfterAuthorization {
        authorizer: RouteAuthorizer::new(Arc::clone(&r.state)),
        armed: AtomicBool::new(true),
        change: Box::new(move || {
            // Real route authorization under B succeeded. Remove the global
            // grant first, then the conflicting field restriction: no complete
            // snapshot permits both selected tenancy and a whole-index search. (A
            // masked field is the conflict: a role showing every field no longer
            // cancels a hiding one, but roles masking differently grant nothing.)
            for role in ["global", "hidden"] {
                let changed = support::request_as(
                    management,
                    "PUT",
                    &format!("{API}/roles/{role}"),
                    Some(b"{}"),
                    Some(ADMIN),
                );
                assert_eq!(changed.status, 200, "{}", changed.text());
            }
            let current = state.config().expect("warm C");
            assert!(
                security_tenant::access(
                    &current,
                    Who::stored("u"),
                    RequestedTenant::Named("global"),
                    security_tenant::View::OFF,
                )
                .is_err()
            );
            let scope = current
                .index_scope(Who::stored("u"), SEARCH, &["docs"])
                .expect("whole C");
            assert!(scope.query.is_none() && scope.hidden.is_empty() && scope.masked.is_empty());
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
    let server = Server::start(
        TcpListener::bind("127.0.0.1:0").expect("listener"),
        support::server_config(),
        router,
        &budget,
    )
    .expect("server");
    let selected = support::request_with(
        server.local_addr(),
        "GET",
        PATH,
        None,
        Some(USER),
        &[("securitytenant", "global")],
    );
    assert_eq!(selected.status, 501, "{}", selected.text());
    let error: Value = serde_json::from_slice(&selected.body).expect("typed error");
    assert_eq!(error["error"]["type"], "unsupported_operation_exception");
    assert_eq!(error["status"], 501);
    assert_eq!(callbacks.load(Ordering::SeqCst), 0, "no SDK invocation");
    assert_eq!(searches.load(Ordering::SeqCst), 0, "no backend search");
    let meter = r.store.meter();
    assert_eq!(
        (meter.total(), meter.bytes_read(), meter.bytes_written()),
        checkpoint
            .lock()
            .expect("checkpoint")
            .take()
            .expect("update after real authorization")
    );
    for (auth, headers, status) in [
        (Some("u:wrong"), vec![("securitytenant", "global")], 401),
        (
            Some(USER),
            vec![("securitytenant", "global"), ("SecurityTenant", "global")],
            400,
        ),
        (Some(USER), vec![("securitytenant", "global")], 403),
    ] {
        let denied = support::request_with(server.local_addr(), "GET", PATH, None, auth, &headers);
        assert_eq!(denied.status, status, "{}", denied.text());
        assert_eq!(callbacks.load(Ordering::SeqCst), 0);
    }
    let ordinary = support::request_as(server.local_addr(), "GET", PATH, None, Some(USER));
    assert_eq!(ordinary.status, 200, "{}", ordinary.text());
    assert_eq!(
        serde_json::from_slice::<Value>(&ordinary.body).expect("search"),
        json!({"hits":{"hits":[]}})
    );
    assert_eq!(callbacks.load(Ordering::SeqCst), 1);
    assert_eq!(searches.load(Ordering::SeqCst), 1);
    assert_eq!(meter.count(S3Op::List), 0);
    server.shutdown();
}

/// Synthetic typed admission isolates the SDK boundary, not JWT verification.
/// Other requests use the fixture's real basic-authentication guard.
struct SyntheticToken(AuthGuard);

impl Guard for SyntheticToken {
    fn admit(&self, request: &Admission<'_>) -> Verdict {
        if request.authorization() == Some("Bearer fixture-token") {
            Verdict::Allow(Some(Identity::token("late".into(), vec!["idp".into()])))
        } else {
            self.0.admit(request)
        }
    }
}

// docs/specs/plugin-rest-context-refusals AC-4
#[test]
fn a_token_plugin_call_cannot_be_reinterpreted_as_a_new_stored_user() {
    let r = rig();
    for (path, body) in [
        (
            "roles/token-wide",
            r#"{"cluster_permissions":["*"],"index_permissions":[{"index_patterns":["*"],"allowed_actions":["*"]}]}"#,
        ),
        (
            "roles/token-hidden",
            r#"{"index_permissions":[{"index_patterns":["docs*"],"allowed_actions":["read"],"masked_fields":["secret"]}]}"#,
        ),
        ("rolesmapping/token-wide", r#"{"backend_roles":["idp"]}"#),
        ("rolesmapping/token-hidden", r#"{"backend_roles":["idp"]}"#),
    ] {
        let made = call(&r, Some(ADMIN), "PUT", &format!("{API}/{path}"), Some(body));
        assert_eq!(made.0, 201, "{made:?}");
    }
    let roles = vec!["idp".to_owned()];
    let initial = r.state.config().expect("warm token policy");
    assert!(initial.user("late").is_none());
    assert!(initial.all_access(Who::token("late", &roles)));
    assert!(
        initial
            .index_scope(Who::token("late", &roles), SEARCH, &["docs"])
            .is_none()
    );
    let callbacks = Arc::new(AtomicUsize::new(0));
    let searches = Arc::new(AtomicUsize::new(0));
    let linked: HashMap<String, Arc<dyn NativeInstance>> = HashMap::from([(
        "selected".to_owned(),
        Arc::new(SearchPlugin(Arc::clone(&callbacks))) as Arc<dyn NativeInstance>,
    )]);
    let backend: Arc<dyn Backend> = Arc::new(SearchBackend::new(
        Arc::new(NodeSearch::new(
            Arc::new(SearchCount(Arc::clone(&searches))),
            Arc::new(WholeIndexGuard::new(Arc::clone(&r.state))),
        )),
        Arc::new(NoBackend),
    ));
    let bus = oss_node::lifecycle_bus::Bus::default();
    let router = install(
        Router::new(),
        r#"{"plugins":[{"id":"selected","tier":"native","grants":["search"]}]}"#,
        &linked,
        &backend,
        || 0,
        &bus,
    )
    .expect("install");
    let checkpoint = Arc::new(Mutex::new(None));
    let recorded = Arc::clone(&checkpoint);
    let state = Arc::clone(&r.state);
    let store = Arc::clone(&r.store);
    let management = r.server.local_addr();
    let authorizer = ChangeAfterAuthorization {
        authorizer: RouteAuthorizer::new(Arc::clone(&r.state)),
        armed: AtomicBool::new(true),
        change: Box::new(move || {
            // Real authorization received a token identity. Remove its grants
            // before creating a same-named stored user with separate roles.
            for (path, body, status) in [
                ("roles/token-wide", "{}", 200),
                ("roles/token-hidden", "{}", 200),
                (
                    "internalusers/late",
                    r#"{"password":"Zz9!longEnough"}"#,
                    201,
                ),
                (
                    "roles/stored-wide",
                    r#"{"cluster_permissions":["*"],"index_permissions":[{"index_patterns":["*"],"allowed_actions":["*"]}]}"#,
                    201,
                ),
                ("rolesmapping/stored-wide", r#"{"users":["late"]}"#, 201),
            ] {
                let changed = support::request_as(
                    management,
                    "PUT",
                    &format!("{API}/{path}"),
                    Some(body.as_bytes()),
                    Some(ADMIN),
                );
                assert_eq!(changed.status, status, "{}", changed.text());
            }
            let current = state.config().expect("warm new identity policy");
            assert!(!current.all_access(Who::token("late", &roles)));
            assert!(!current.indices_allow(Who::token("late", &roles), SEARCH, &["docs"]));
            assert!(
                current
                    .index_scope(Who::token("late", &roles), SEARCH, &["docs"])
                    .is_none()
            );
            assert!(current.all_access(Who::stored("late")));
            let stored = current
                .index_scope(Who::stored("late"), SEARCH, &["docs"])
                .expect("stored whole grant");
            assert!(stored.query.is_none() && stored.hidden.is_empty() && stored.masked.is_empty());
            let meter = store.meter();
            *recorded.lock().expect("checkpoint") =
                Some((meter.total(), meter.bytes_read(), meter.bytes_written()));
        }),
    };
    let auth = Authenticator::new(Arc::clone(&r.state), Arc::clone(&r.clock));
    let router = router
        .with_guard(Arc::new(SyntheticToken(AuthGuard(Arc::new(auth), None))))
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
    let denied = support::request_as(
        server.local_addr(),
        "GET",
        PATH,
        None,
        Some("raw:Bearer fixture-token"),
    );
    assert_eq!(denied.status, 501, "{}", denied.text());
    let error: Value = serde_json::from_slice(&denied.body).expect("typed refusal");
    assert_eq!(error["error"]["type"], "unsupported_operation_exception");
    assert_eq!(error["status"], 501);
    assert_eq!(callbacks.load(Ordering::SeqCst), 0, "no SDK invocation");
    assert_eq!(searches.load(Ordering::SeqCst), 0, "no backend search");
    let meter = r.store.meter();
    assert_eq!(
        (meter.total(), meter.bytes_read(), meter.bytes_written()),
        checkpoint
            .lock()
            .expect("checkpoint")
            .take()
            .expect("update after typed authorization")
    );
    let ordinary = support::request_as(
        server.local_addr(),
        "GET",
        PATH,
        None,
        Some("late:Zz9!longEnough"),
    );
    assert_eq!(ordinary.status, 200, "{}", ordinary.text());
    assert_eq!(
        serde_json::from_slice::<Value>(&ordinary.body).expect("search"),
        json!({"hits":{"hits":[]}})
    );
    assert_eq!(callbacks.load(Ordering::SeqCst), 1);
    assert_eq!(searches.load(Ordering::SeqCst), 1);
    assert_eq!(meter.count(S3Op::List), 0);
    server.shutdown();
}
