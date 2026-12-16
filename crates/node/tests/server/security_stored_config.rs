//! The editable `securityconfig` and the persisted `plugins.security.*`
//! settings (docs/specs/security-parity/SPEC.md, slice 8).

use crate::support;

use std::collections::BTreeMap;
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_format::DocKind;
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_meta::DocSet;
use oss_node::security_auth::{AuthGuard, Authenticator};
use oss_node::security_route::{
    SecurityService, account_routes, compat_routes, config_routes, routes,
};
use oss_node::security_runtime::SecurityRuntime;
use oss_node::security_state::{Clock, SecurityState};
use oss_rest::{Router, Server};
use serde_json::Value;

const BUF: usize = 1 << 16;
const API: &str = "/_plugins/_security/api";
pub(crate) const ADMIN: &str = "admin:Adm1n!Password";
pub(crate) const INTERVAL: u64 = 10_000;

pub(crate) struct Rig {
    pub(crate) server: Server,
    pub(crate) store: Arc<Emulator>,
    pub(crate) now: Arc<AtomicU64>,
    pub(crate) runtime: Arc<SecurityRuntime>,
    pub(crate) audit: Arc<oss_node::security_audit::Audit>,
    pub(crate) lines: Arc<std::sync::Mutex<Vec<u8>>>,
}

pub(crate) fn rig() -> Rig {
    rig_with(None)
}

pub(crate) fn rig_with(obo: Option<Arc<oss_node::security_tokens::Obo>>) -> Rig {
    rig_full(obo, None, 1_000_000)
}

/// A rig whose authenticator also takes Kerberos tokens with `acceptor`, its clock at `now_ms`.
pub(crate) fn rig_kerberos(acceptor: oss_node::security_kerberos::Acceptor, now_ms: u64) -> Rig {
    rig_full(None, Some(acceptor), now_ms)
}

fn rig_full(
    obo: Option<Arc<oss_node::security_tokens::Obo>>,
    kerberos: Option<oss_node::security_kerberos::Acceptor>,
    now_ms: u64,
) -> Rig {
    let store = Arc::new(Emulator::new(1 << 28, 5));
    let now = Arc::new(AtomicU64::new(now_ms));
    let clock: Clock = {
        let now = Arc::clone(&now);
        Arc::new(move || now.load(Ordering::SeqCst))
    };
    let blobs = Arc::clone(&store) as Arc<dyn BlobStore>;
    let budget = MemoryBudget::new(
        &BudgetConfig::new(128 << 20)
            .with_pool(Pool::RequestBodies, 64 << 20)
            .expect("fits"),
    );
    let runtime = Arc::new(SecurityRuntime::new());
    let hash = bcrypt::hash("Adm1n!Password", 4).expect("hashes");
    let state = Arc::new(
        SecurityState::new(
            &blobs,
            "",
            BUF,
            INTERVAL,
            ("admin".to_owned(), hash),
            &budget,
            Arc::clone(&clock),
        )
        .expect("state")
        .with_stored_config(&blobs, "", &budget)
        .expect("stored")
        .with_runtime(Arc::clone(&runtime)),
    );
    let service = Arc::new(
        SecurityService::new(&blobs, "", BUF, 4)
            .expect("service")
            .with_state(Arc::clone(&state))
            .with_runtime(Arc::clone(&runtime))
            .with_stored_config(&blobs, "")
            .expect("stored"),
    );
    let lines = Arc::new(std::sync::Mutex::new(Vec::new()));
    let audit = oss_node::security_audit::Audit::start_with(
        oss_node::security_setting::AuditSettings::none(),
        Some(Box::new(oss_node::security_audit::Shared(Arc::clone(
            &lines,
        )))),
        Box::new(|| 1_800_000_000_000),
        Some((Arc::clone(&state), Arc::clone(&runtime))),
    )
    .expect("audit");
    let mut auth = Authenticator::new(Arc::clone(&state), clock);
    if let Some(obo) = &obo {
        auth = auth.with_obo(Arc::clone(obo), Arc::clone(&runtime));
    }
    if let Some(acceptor) = kerberos {
        auth = auth.with_kerberos(Arc::new(acceptor), Arc::clone(&runtime));
    }
    let auth = Arc::new(auth);
    let router = routes(Router::new(), &service).expect("routes");
    let router = compat_routes(router, &service, Some(&state)).expect("compat routes");
    let router = config_routes(router, &service, &state).expect("config routes");
    let router =
        oss_node::security_route::audit_routes(router, &service, &audit).expect("audit routes");
    let router = oss_node::security_route::token_routes(router, &service, obo).expect("tokens");
    let router = account_routes(router, &service, &state)
        .expect("account routes")
        .with_guard(Arc::new(AuthGuard(auth, Some(Arc::clone(&audit)))))
        .with_response_hook(Arc::new(
            oss_node::security_audit::internal::InternalConfig::new(Arc::clone(&audit), "rig-node"),
        ));
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    Rig {
        server,
        store,
        now,
        runtime,
        audit,
        lines,
    }
}

pub(crate) fn call(
    r: &Rig,
    auth: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> (u16, String) {
    let reply = support::request_as(
        r.server.local_addr(),
        method,
        &format!("{API}{path}"),
        body.map(str::as_bytes),
        Some(auth),
    );
    (reply.status, reply.text())
}

pub(crate) fn settings(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn allow_writes(r: &Rig) {
    r.runtime.apply(&settings(&[(
        "plugins.security.restapi.allow_securityconfig_modification",
        "true",
    )]));
}

pub(crate) fn make_user(r: &Rig, name: &str) {
    let put = call(
        r,
        ADMIN,
        "PUT",
        &format!("/internalusers/{name}"),
        Some(r#"{"password":"Zz9!longEnough"}"#),
    );
    assert!(put.0 == 200 || put.0 == 201, "{put:?}");
}

const BASIC_OFF: &str = r#"{"dynamic":{"multi_rolespan_enabled":false,"authc":{"basic_internal_auth_domain":{"http_authenticator":{"type":"basic","challenge":true},"authentication_backend":{"type":"intern"},"http_enabled":false,"order":4}}}}"#;

// docs/specs/security-parity AC-3
#[test]
fn a_write_is_refused_until_the_cluster_setting_allows_it() {
    let r = rig();
    let refused = call(&r, ADMIN, "PUT", "/securityconfig/config", Some(BASIC_OFF));
    assert_eq!(refused.0, 403, "{}", refused.1);
    allow_writes(&r);
    let saved = call(&r, ADMIN, "PUT", "/securityconfig/config", Some(BASIC_OFF));
    assert_eq!(
        saved,
        (
            200,
            r#"{"status":"OK","message":"'config' updated."}"#.to_owned()
        )
    );
    let set = DocSet::new(
        Arc::clone(&r.store) as Arc<dyn BlobStore>,
        "",
        DocKind::SecuritySettings,
    )
    .expect("set");
    let (mut marker, mut doc) = (vec![0u8; BUF], vec![0u8; BUF]);
    assert!(
        set.get("config", &mut marker, &mut doc)
            .expect("reads")
            .is_some()
    );
}

// docs/specs/security-parity AC-4
#[test]
fn a_body_the_plugin_would_refuse_stores_nothing() {
    let r = rig();
    allow_writes(&r);
    let before: u64 = S3Op::ALL.iter().map(|op| r.store.meter().count(*op)).sum();
    for body in [
        "not json",
        r#"{"dynamic":{"bogus":true}}"#,
        r#"{"dynamic":{"authc":{"k":{"http_authenticator":{"type":"spnego"}}}}}"#,
    ] {
        let got = call(&r, ADMIN, "PUT", "/securityconfig/config", Some(body));
        assert_eq!(got.0, 400, "{body}: {}", got.1);
    }
    let writes = r.store.meter().count(S3Op::Put);
    assert_eq!(
        writes, 0,
        "refusals write nothing ({before} requests before)"
    );
}

// docs/specs/security-parity AC-5
#[test]
fn the_static_administrator_signs_in_whatever_is_stored() {
    let r = rig();
    make_user(&r, "u");
    allow_writes(&r);
    assert_eq!(call(&r, "u:Zz9!longEnough", "GET", "/account", None).0, 200);
    let saved = call(&r, ADMIN, "PUT", "/securityconfig/config", Some(BASIC_OFF));
    assert_eq!(saved.0, 200, "{}", saved.1);
    // The write is seen at once on the node that made it.
    assert_eq!(
        call(&r, "u:Zz9!longEnough", "GET", "/account", None).0,
        401,
        "the basic domain is switched off"
    );
    assert_eq!(call(&r, ADMIN, "GET", "/securityconfig", None).0, 200);
}

// docs/specs/security-parity AC-6
#[test]
fn the_answer_is_what_is_enforced_and_a_patch_edits_it() {
    let r = rig();
    allow_writes(&r);
    call(&r, ADMIN, "PUT", "/securityconfig/config", Some(BASIC_OFF));
    let got = call(&r, ADMIN, "GET", "/securityconfig", None);
    let body: Value = serde_json::from_str(&got.1).expect("json");
    let dynamic = &body["config"]["dynamic"];
    assert_eq!(dynamic["multi_rolespan_enabled"], false);
    assert_eq!(
        dynamic["authc"]["basic_internal_auth_domain"]["http_enabled"],
        false
    );
    let patched = call(
        &r,
        ADMIN,
        "PATCH",
        "/securityconfig",
        Some(r#"[{"op":"replace","path":"/config/dynamic/multi_rolespan_enabled","value":true}]"#),
    );
    assert_eq!(patched.0, 200, "{}", patched.1);
    let got = call(&r, ADMIN, "GET", "/securityconfig", None);
    let body: Value = serde_json::from_str(&got.1).expect("json");
    assert_eq!(body["config"]["dynamic"]["multi_rolespan_enabled"], true);
    let bad = call(
        &r,
        ADMIN,
        "PATCH",
        "/securityconfig",
        Some(r#"[{"op":"add","path":"/config/dynamic/nope","value":1}]"#),
    );
    assert_eq!(bad.0, 400, "{}", bad.1);
}

// docs/specs/security-parity AC-7
#[test]
fn a_stored_document_that_does_not_check_leaves_the_node_serving_the_defaults() {
    let r = rig();
    make_user(&r, "u");
    let set = DocSet::new(
        Arc::clone(&r.store) as Arc<dyn BlobStore>,
        "",
        DocKind::SecuritySettings,
    )
    .expect("set");
    let mut marker = vec![0u8; BUF];
    set.put(
        "config",
        br#"{"dynamic":{"authc":{"x":{"http_authenticator":{"type":"spnego"}}}}}"#,
        false,
        &mut marker,
    )
    .expect("stored");
    r.now.fetch_add(INTERVAL + 1, Ordering::SeqCst);
    assert_eq!(call(&r, "u:Zz9!longEnough", "GET", "/account", None).0, 200);
    assert_eq!(call(&r, ADMIN, "GET", "/securityconfig", None).0, 200);
}

// docs/specs/security-parity AC-9
#[test]
fn reading_the_stored_configuration_costs_one_marker_an_interval_and_none_between() {
    let r = rig();
    call(&r, ADMIN, "GET", "/securityconfig", None);
    let gets = |r: &Rig| r.store.meter().count(S3Op::Get);
    let after_first = gets(&r);
    for _ in 0..20 {
        call(&r, ADMIN, "GET", "/securityconfig", None);
    }
    assert_eq!(gets(&r), after_first, "a held snapshot reads nothing");
    r.now.fetch_add(INTERVAL + 1, Ordering::SeqCst);
    let before = gets(&r);
    call(&r, ADMIN, "GET", "/securityconfig", None);
    assert_eq!(
        gets(&r) - before,
        6,
        "five sets and the settings set, one marker each, nothing changed"
    );
}

// docs/specs/security-parity AC-8
#[test]
fn roles_enabled_opens_the_management_api_to_the_roles_it_lists() {
    let r = rig();
    make_user(&r, "u");
    let role = call(
        &r,
        ADMIN,
        "PUT",
        "/roles/ops",
        Some(r#"{"cluster_permissions":["*"]}"#),
    );
    assert!(role.0 == 200 || role.0 == 201, "{role:?}");
    let map = call(
        &r,
        ADMIN,
        "PUT",
        "/rolesmapping/ops",
        Some(r#"{"users":["u"]}"#),
    );
    assert!(map.0 == 200 || map.0 == 201, "{map:?}");
    r.now.fetch_add(INTERVAL + 1, Ordering::SeqCst);
    assert_eq!(
        call(&r, "u:Zz9!longEnough", "GET", "/securityconfig", None).0,
        403
    );
    r.runtime.apply(&settings(&[(
        "plugins.security.restapi.roles_enabled",
        "ops",
    )]));
    r.now.fetch_add(INTERVAL + 1, Ordering::SeqCst);
    assert_eq!(
        call(&r, "u:Zz9!longEnough", "GET", "/securityconfig", None).0,
        200
    );
}

// docs/specs/security-parity AC-8
#[test]
fn the_password_rule_and_its_message_apply_to_internal_users() {
    let r = rig();
    r.runtime.apply(&settings(&[
        (
            "plugins.security.password.validation_regex",
            "^[A-Za-z0-9!]{12,}$",
        ),
        (
            "plugins.security.password.validation_error_message",
            "twelve letters or digits",
        ),
    ]));
    let refused = call(
        &r,
        ADMIN,
        "PUT",
        "/internalusers/w",
        Some(r#"{"password":"Zz9 long enough"}"#),
    );
    assert_eq!(refused.0, 400, "{}", refused.1);
    assert!(
        refused.1.contains("twelve letters or digits"),
        "{}",
        refused.1
    );
    let ok = call(
        &r,
        ADMIN,
        "PUT",
        "/internalusers/w",
        Some(r#"{"password":"Zz9!longEnough"}"#),
    );
    assert_eq!(ok.0, 201, "{}", ok.1);
}

// docs/specs/security-parity AC-8
#[test]
fn a_disabled_endpoint_refuses_the_role_but_never_the_static_administrator() {
    let r = rig();
    make_user(&r, "u");
    call(
        &r,
        ADMIN,
        "PUT",
        "/roles/ops",
        Some(r#"{"cluster_permissions":["*"]}"#),
    );
    call(
        &r,
        ADMIN,
        "PUT",
        "/rolesmapping/ops",
        Some(r#"{"users":["u"]}"#),
    );
    r.runtime.apply(&settings(&[
        ("plugins.security.restapi.roles_enabled", "ops"),
        (
            "plugins.security.restapi.endpoints_disabled.ops.INTERNALUSERS",
            "PUT",
        ),
        (
            "plugins.security.restapi.endpoints_disabled.all_access.INTERNALUSERS",
            "*",
        ),
        (
            "plugins.security.restapi.endpoints_disabled.ops.ROLES",
            "PUT,PATCH",
        ),
        (
            "plugins.security.restapi.endpoints_disabled.ops.ACTIONGROUPS",
            "GET",
        ),
    ]));
    r.now.fetch_add(INTERVAL + 1, Ordering::SeqCst);
    let user = "u:Zz9!longEnough";
    assert_eq!(call(&r, user, "GET", "/internalusers", None).0, 200);
    assert_eq!(
        call(
            &r,
            user,
            "PUT",
            "/internalusers/x",
            Some(r#"{"password":"Zz9!longEnough"}"#)
        )
        .0,
        403
    );
    assert_eq!(call(&r, ADMIN, "GET", "/internalusers", None).0, 200);
    // The whole-kind write and read forms of a disabled endpoint are refused too
    // (docs/specs/security-parity AC-13, AC-12).
    let role = r#"{"x":{"cluster_permissions":["cluster_monitor"]}}"#;
    assert_eq!(call(&r, user, "PUT", "/roles", Some(role)).0, 403);
    let add = r#"[{"op":"add","path":"/x","value":{"cluster_permissions":["cluster_monitor"]}}]"#;
    assert_eq!(call(&r, user, "PATCH", "/roles", Some(add)).0, 403);
    assert_eq!(call(&r, user, "GET", "/actiongroup", None).0, 403);
    assert_eq!(call(&r, user, "GET", "/actiongroups", None).0, 403);
    assert_eq!(call(&r, ADMIN, "PUT", "/roles", Some(role)).0, 200);
}
