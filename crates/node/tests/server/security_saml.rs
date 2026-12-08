//! SAML sign-in through a served node (docs/adr/0146): the 401 names the IdP, the exchange is
//! open and answers a bearer token, the token signs in with the response's roles, and
//! `authinfo` and `dashboardsinfo` show the logout URL and the SAML sign-in option.

use crate::support;

use std::net::TcpListener;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use oss_blob::{BlobStore, Emulator};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::security_auth::{AuthGuard, Authenticator};
use oss_node::security_authz::RouteAuthorizer;
use oss_node::security_route::SecurityService;
use oss_node::security_saml::service::Saml;
use oss_node::security_saml::settings::{Metadata, SamlSettings};
use oss_node::security_saml::token::{Expiry, derive_key};
use oss_node::security_state::{Clock, SecurityState};
use oss_rest::{Router, Server};

#[allow(dead_code, unreachable_pub)]
#[path = "../../src/security_saml/test_idp.rs"]
pub mod test_idp;

use test_idp::{BASE, IDP, Idp, NOW, REQUEST, SP};

const SLO: &str = "https://idp.example.com/slo";
const AUTHTOKEN: &str = "/_plugins/_security/api/authtoken";

struct Rig {
    server: Server,
    idp: Idp,
}

fn rig() -> Rig {
    let idp = Idp::new();
    let clock: Clock = Arc::new(|| 1_000_000);
    let blobs = Arc::new(Emulator::new(1 << 28, 5)) as Arc<dyn BlobStore>;
    let budget = MemoryBudget::new(
        &BudgetConfig::new(128 << 20)
            .with_pool(Pool::RequestBodies, 64 << 20)
            .expect("fits"),
    );
    let hash = bcrypt::hash("Adm1n!Password", 4).expect("hashes");
    let state = Arc::new(
        SecurityState::new(
            &blobs,
            "",
            1 << 16,
            10_000,
            ("admin".to_owned(), hash),
            &budget,
            Arc::clone(&clock),
        )
        .expect("state"),
    );
    let settings = SamlSettings {
        metadata: Metadata::Content(
            idp.metadata("https://idp.example.com/sso", Some(SLO))
                .into_bytes(),
        ),
        idp_entity_id: IDP.to_owned(),
        sp_entity_id: SP.to_owned(),
        dashboards_url: "https://dash.example.com".to_owned(),
        key: derive_key("dGhlIHNhbWwgZXhjaGFuZ2Uga2V5IG9mIHRoaXMgdGVzdCBpZHA").expect("key"),
        roles_key: Some("roles".to_owned()),
        roles_separator: None,
        subject_key: None,
        expiry: Expiry::default(),
        force_authn: None,
        allow_private: false,
    };
    let at = u64::try_from(NOW).expect("positive");
    let saml = Saml::new(
        settings,
        Arc::new(|_| Err("no network".to_owned())),
        Arc::new(move || at),
    )
    .expect("domain");
    let saml = oss_node::security_saml::slot::SamlSlot::fixed(saml);
    let service = Arc::new(
        SecurityService::new(&blobs, "", 1 << 16, 4)
            .expect("service")
            .with_state(Arc::clone(&state))
            .with_saml(Arc::clone(&saml)),
    );
    let auth = Authenticator::new(Arc::clone(&state), clock).with_saml(saml);
    let router = oss_node::security_route::all(
        Router::new(),
        &service,
        &state,
        &Arc::new(oss_node::security_certs::Certificates::new("n1", "c")),
    )
    .expect("routes")
    .with_guard(Arc::new(AuthGuard(Arc::new(auth), None)))
    .with_authorizer(Arc::new(RouteAuthorizer::new(state)));
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    Rig { server, idp }
}

fn post(r: &Rig, path: &str, body: &str) -> support::Reply {
    support::request_as(
        r.server.local_addr(),
        "POST",
        path,
        Some(body.as_bytes()),
        None,
    )
}

fn exchange_body(xml: &str) -> String {
    format!(
        r#"{{"SAMLResponse":"{}","RequestId":"{REQUEST}"}}"#,
        STANDARD.encode(xml)
    )
}

fn bearer(answer: &str) -> String {
    let v: serde_json::Value = serde_json::from_str(answer).expect("json");
    v["authorization"]
        .as_str()
        .expect("authorization")
        .to_owned()
}

#[test]
fn a_saml_login_signs_in_with_the_responses_roles() {
    let r = rig();
    let refused = support::request_as(
        r.server.local_addr(),
        "GET",
        "/_plugins/_security/authinfo",
        None,
        None,
    );
    assert_eq!(refused.status, 401);
    let challenge = refused.header("www-authenticate").expect("challenge");
    assert!(
        challenge.starts_with("X-Security-IdP realm=\"OpenSearch Security\" location=\"https://idp.example.com/sso?SAMLRequest="),
        "{challenge}"
    );
    assert!(challenge.contains("requestId=\"ONELOGIN_"), "{challenge}");

    let reply = post(&r, AUTHTOKEN, &exchange_body(&r.idp.sign(BASE, "_assert1")));
    assert_eq!(reply.status, 200, "{}", reply.text());
    let token = bearer(&reply.text());
    assert!(token.starts_with("bearer "));

    let auth = format!("raw:Bearer {}", token.trim_start_matches("bearer "));
    let info = support::request_as(
        r.server.local_addr(),
        "GET",
        "/_plugins/_security/authinfo",
        None,
        Some(&auth),
    );
    assert_eq!(info.status, 200, "{}", info.text());
    let info: serde_json::Value = serde_json::from_str(&info.text()).expect("json");
    assert_eq!(info["user_name"], "alice@example.com");
    assert_eq!(
        info["backend_roles"],
        serde_json::json!(["admin", "reader"])
    );
    let logout = info["sso_logout_url"].as_str().expect("a logout url");
    assert!(
        logout.starts_with(&format!("{SLO}?SAMLRequest=")),
        "{logout}"
    );

    let dash = support::request_as(
        r.server.local_addr(),
        "GET",
        "/_plugins/_security/dashboardsinfo",
        None,
        Some(&auth),
    );
    let dash: serde_json::Value = serde_json::from_str(&dash.text()).expect("json");
    assert_eq!(
        dash["sign_in_options"],
        serde_json::json!(["BASIC", "SAML"])
    );
}

#[test]
fn a_replayed_or_forged_response_is_refused_with_the_challenge() {
    let r = rig();
    let signed = r.idp.sign(BASE, "_assert1");
    assert_eq!(post(&r, AUTHTOKEN, &exchange_body(&signed)).status, 200);
    let again = post(&r, AUTHTOKEN, &exchange_body(&signed));
    assert_eq!(again.status, 401);
    assert!(
        again
            .header("www-authenticate")
            .is_some_and(|c| c.starts_with("X-Security-IdP"))
    );
    let forged = Idp::new().sign(&BASE.replacen("_assert1", "_assert9", 1), "_assert9");
    assert_eq!(post(&r, AUTHTOKEN, &exchange_body(&forged)).status, 401);
    let bad = post(&r, AUTHTOKEN, "{}");
    assert_eq!(bad.status, 400, "{}", bad.text());
    assert!(bad.text().contains("SAMLResponse is missing from request"));
    assert_eq!(post(&r, AUTHTOKEN, "not json").status, 400);
}

#[test]
fn the_legacy_prefix_serves_the_exchange_and_other_paths_stay_closed() {
    let r = rig();
    let signed = r.idp.sign(BASE, "_assert1");
    let reply = post(
        &r,
        "/_opendistro/_security/api/authtoken",
        &exchange_body(&signed),
    );
    assert_eq!(reply.status, 200, "{}", reply.text());
    // Only the exchange is open: a POST elsewhere without credentials is still refused.
    assert_eq!(
        post(&r, "/_plugins/_security/api/roles/x", "{}").status,
        401
    );
    let token = bearer(&reply.text());
    let wrong = format!("raw:Bearer {}x", token.trim_start_matches("bearer "));
    let refused = support::request_as(
        r.server.local_addr(),
        "GET",
        "/_plugins/_security/authinfo",
        None,
        Some(&wrong),
    );
    assert_eq!(refused.status, 401);
}
