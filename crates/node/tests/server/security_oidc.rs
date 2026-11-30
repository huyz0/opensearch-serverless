//! OpenID Connect authentication (docs/specs/security-complete/SPEC.md,
//! slice 6, ADR 0093). The provider is a table of answers the node's fetcher
//! is handed; the tokens and key sets are minted by
//! `fixtures/security-oidc/mint.py` with PyJWT, not by the code under test.

use crate::security_authn::{Rig, call, make_user, rig_built};

use oss_blob::Emulator;
use oss_coordinator::security::Rules;
use oss_node::security_fetch::Fetch;
use oss_node::security_jwt::{Jwt, WallClock};
use oss_node::security_oidc::{Discovery, Live, MAX_STALE_SECS};
use oss_node::security_setting::{JwtSettings, Keys};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const FIXTURE: &str = include_str!("../../../../fixtures/security-oidc/oidc.json");
const DISCOVERY: &str = "https://idp.example/.well-known/openid-configuration";
const KEYS: &str = "https://idp.example/keys";
const AUTHINFO: &str = "/_plugins/_security/authinfo";

fn fixture() -> Value {
    serde_json::from_str(FIXTURE).expect("oidc.json")
}

fn text(v: &Value) -> &str {
    v.as_str().expect("string")
}

/// The provider: what each address answers, and how often it was asked.
struct Provider {
    answers: Mutex<HashMap<String, Vec<u8>>>,
    down: Mutex<bool>,
    gets: AtomicUsize,
}

impl Provider {
    fn serve(&self, url: &str, body: &Value) {
        let mut answers = self.answers.lock().expect("lock");
        answers.insert(url.to_owned(), body.to_string().into_bytes());
    }

    fn fetch(self: &Arc<Self>) -> Fetch {
        let me = Arc::clone(self);
        Arc::new(move |url| {
            me.gets.fetch_add(1, Ordering::SeqCst);
            if *me.down.lock().expect("lock") {
                return Err("provider down".to_owned());
            }
            let answers = me.answers.lock().expect("lock");
            answers.get(url).cloned().ok_or_else(|| "404".to_owned())
        })
    }
}

struct Oidc {
    rig: Rig,
    live: Arc<Live>,
    provider: Arc<Provider>,
    /// The wall clock, in seconds.
    wall: Arc<AtomicU64>,
}

fn provider(keys: &Value) -> Arc<Provider> {
    let p = Arc::new(Provider {
        answers: Mutex::new(HashMap::new()),
        down: Mutex::new(false),
        gets: AtomicUsize::new(0),
    });
    let f = fixture();
    p.serve(
        DISCOVERY,
        &serde_json::json!({"issuer": f["issuer"], "jwks_uri": KEYS}),
    );
    p.serve(KEYS, keys);
    p
}

fn settings() -> JwtSettings {
    let f = fixture();
    JwtSettings {
        keys: Keys::Discovered(Discovery {
            url: DISCOVERY.to_owned(),
            jwks_uri: None,
            refresh_secs: 600,
        }),
        rules: Rules {
            roles_key: Some("roles".to_owned()),
            audience: Some(text(&f["audience"]).to_owned()),
            ..Rules::default()
        },
    }
}

/// A node whose keys have not been fetched yet.
fn cold(keys: &Value) -> Oidc {
    let provider = provider(keys);
    let wall = Arc::new(AtomicU64::new(1_800_000_000));
    let cell: Arc<Mutex<Option<Arc<Live>>>> = Arc::new(Mutex::new(None));
    let rig = {
        let (provider, wall, cell) = (Arc::clone(&provider), Arc::clone(&wall), Arc::clone(&cell));
        rig_built(
            Arc::new(Emulator::new(1 << 28, 5)),
            Some(settings()),
            move |s, _| {
                let Keys::Discovered(d) = &s.keys else {
                    panic!("discovered keys")
                };
                let clock: WallClock = {
                    let wall = Arc::clone(&wall);
                    Arc::new(move || wall.load(Ordering::SeqCst))
                };
                let live = Live::new(
                    d.clone(),
                    s.rules.clone(),
                    provider.fetch(),
                    Arc::clone(&clock),
                );
                *cell.lock().expect("lock") = Some(Arc::clone(&live));
                Jwt::live(live, clock)
            },
        )
    };
    let live = cell.lock().expect("lock").take().expect("built");
    Oidc {
        rig,
        live,
        provider,
        wall,
    }
}

/// A node that has fetched `keys` once.
fn warm(keys: &Value) -> Oidc {
    let o = cold(keys);
    o.live.refresh().expect("first fetch");
    o
}

fn bearer(o: &Oidc, token: &str) -> (u16, String) {
    // Each request lands in its own throttle window.
    o.rig.now.fetch_add(11_000, Ordering::SeqCst);
    call(
        &o.rig,
        Some(&format!("raw:Bearer {token}")),
        "GET",
        AUTHINFO,
        None,
    )
}

fn unauthorized() -> (u16, String) {
    (401, "Unauthorized".to_owned())
}

// AC-26
#[test]
fn a_token_signed_by_a_discovered_key_authenticates() {
    let f = fixture();
    let o = warm(&f["jwks_initial"]);
    for name in ["rsa_1", "ec_1"] {
        let got = bearer(&o, text(&f["valid"][name]));
        assert_eq!(got.0, 200, "{name}: {got:?}");
        let body: Value = serde_json::from_str(&got.1).expect("json");
        assert_eq!(body["user_name"], "oidc-user", "{name}");
        assert_eq!(
            body["backend_roles"],
            serde_json::json!(["analyst"]),
            "{name}"
        );
    }
}

// AC-26
#[test]
fn a_token_without_a_kid_is_tried_against_the_keys() {
    let f = fixture();
    let o = warm(&f["jwks_initial"]);
    assert_eq!(bearer(&o, text(&f["valid"]["no_kid"])).0, 200);
}

// AC-26
#[test]
fn the_issuer_is_the_discovery_documents() {
    let f = fixture();
    let o = warm(&f["jwks_initial"]);
    for name in ["wrong_issuer", "no_issuer", "wrong_audience"] {
        assert_eq!(
            bearer(&o, text(&f["invalid"][name])),
            unauthorized(),
            "{name}"
        );
    }
    // Another provider's discovery document makes another issuer the right one.
    o.provider.serve(
        DISCOVERY,
        &serde_json::json!({"issuer": "https://other.example", "jwks_uri": KEYS}),
    );
    o.live.refresh().expect("refetch");
    assert_eq!(bearer(&o, text(&f["valid"]["rsa_1"])), unauthorized());
    assert_eq!(bearer(&o, text(&f["invalid"]["wrong_issuer"])).0, 200);
}

// AC-27
#[test]
fn before_the_first_fetch_tokens_are_401_and_basic_works() {
    let f = fixture();
    let o = cold(&f["jwks_initial"]);
    assert_eq!(bearer(&o, text(&f["valid"]["rsa_1"])), unauthorized());
    assert_eq!(
        call(
            &o.rig,
            Some(crate::security_authn::ADMIN),
            "GET",
            AUTHINFO,
            None
        )
        .0,
        200
    );
    make_user(&o.rig, "u", "Zz9!longEnough");
    o.live.refresh().expect("the provider comes up");
    assert_eq!(bearer(&o, text(&f["valid"]["rsa_1"])).0, 200);
}

// AC-27
#[test]
fn a_failed_refresh_keeps_the_last_good_keys() {
    let f = fixture();
    let o = warm(&f["jwks_initial"]);
    *o.provider.down.lock().expect("lock") = true;
    assert!(o.live.refresh().is_err());
    assert_eq!(o.live.last_error().as_deref(), Some("provider down"));
    assert_eq!(bearer(&o, text(&f["valid"]["rsa_1"])).0, 200);
    // A key set with nothing to sign with is a failure too, not an empty set.
    *o.provider.down.lock().expect("lock") = false;
    o.provider.serve(KEYS, &serde_json::json!({"keys": []}));
    assert!(o.live.refresh().is_err());
    assert_eq!(bearer(&o, text(&f["valid"]["rsa_1"])).0, 200);
}

// AC-27
#[test]
fn keys_older_than_a_day_without_a_refresh_are_dropped() {
    let f = fixture();
    let o = warm(&f["jwks_initial"]);
    *o.provider.down.lock().expect("lock") = true;
    // The token's own clock stays before 2100, so only the keys can fail it.
    o.wall.fetch_add(MAX_STALE_SECS - 1, Ordering::SeqCst);
    assert!(o.live.refresh().is_err());
    assert_eq!(bearer(&o, text(&f["valid"]["rsa_1"])).0, 200);
    o.wall.fetch_add(1, Ordering::SeqCst);
    assert!(o.live.refresh().is_err());
    assert_eq!(bearer(&o, text(&f["valid"]["rsa_1"])), unauthorized());
}

// AC-28
#[test]
fn an_unknown_kid_is_refused_and_asks_for_one_refresh_a_minute() {
    let f = fixture();
    let o = warm(&f["jwks_initial"]);
    let fetched = o.provider.gets.load(Ordering::SeqCst);
    for _ in 0..5 {
        assert_eq!(
            bearer(&o, text(&f["invalid"]["unknown_kid"])),
            unauthorized()
        );
    }
    assert_eq!(o.live.asks(), 1, "five unknown kids, one ask");
    assert_eq!(
        o.provider.gets.load(Ordering::SeqCst),
        fetched,
        "the request path makes no call"
    );
    o.wall.fetch_add(59, Ordering::SeqCst);
    assert_eq!(
        bearer(&o, text(&f["invalid"]["unknown_kid"])),
        unauthorized()
    );
    assert_eq!(o.live.asks(), 1, "59 seconds on, still the same minute");
    o.wall.fetch_add(1, Ordering::SeqCst);
    assert_eq!(
        bearer(&o, text(&f["invalid"]["unknown_kid"])),
        unauthorized()
    );
    assert_eq!(o.live.asks(), 2);
}

// AC-28
#[test]
fn a_rotated_key_works_after_the_refresh() {
    let f = fixture();
    let o = warm(&f["jwks_initial"]);
    assert_eq!(bearer(&o, text(&f["valid"]["rsa_2"])), unauthorized());
    o.provider.serve(KEYS, &f["jwks_rotated"]);
    o.live.refresh().expect("refetch");
    assert_eq!(bearer(&o, text(&f["valid"]["rsa_2"])).0, 200);
    assert_eq!(bearer(&o, text(&f["valid"]["rsa_1"])).0, 200);
}

// AC-29
#[test]
fn a_shared_secret_in_the_key_set_verifies_nothing() {
    let f = fixture();
    let o = warm(&f["jwks_initial"]);
    assert_eq!(
        bearer(&o, text(&f["invalid"]["hs256_with_the_oct_key"])),
        unauthorized()
    );
}

// AC-29
#[test]
fn keys_that_cannot_sign_are_skipped() {
    let f = fixture();
    let o = warm(&f["jwks_initial"]);
    for name in [
        "small_rsa_key",
        "enc_key",
        "rs256_header_on_the_ec_key",
        "es256_header_on_the_rsa_key",
        "alg_none",
    ] {
        assert_eq!(
            bearer(&o, text(&f["invalid"][name])),
            unauthorized(),
            "{name}"
        );
    }
}

// AC-29
#[test]
fn a_token_claiming_another_keys_kid_is_refused() {
    let f = fixture();
    let o = warm(&f["jwks_rotated"]);
    assert_eq!(
        bearer(&o, text(&f["invalid"]["kid_of_another_key"])),
        unauthorized()
    );
    assert_eq!(
        o.live.asks(),
        0,
        "a known kid with a bad signature asks for nothing"
    );
}

// AC-31
#[test]
fn securityconfig_lists_the_openid_domain() {
    let f = fixture();
    let o = warm(&f["jwks_initial"]);
    o.rig.now.fetch_add(11_000, Ordering::SeqCst);
    let got = call(
        &o.rig,
        Some(crate::security_authn::ADMIN),
        "GET",
        "/_plugins/_security/api/securityconfig",
        None,
    );
    assert_eq!(got.0, 200, "{got:?}");
    let v: Value = serde_json::from_str(&got.1).expect("json");
    let authc = &v["config"]["dynamic"]["authc"];
    let domain = &authc["openid_auth_domain"]["http_authenticator"];
    assert_eq!(domain["type"], "openid");
    assert_eq!(domain["config"]["openid_connect_url"], DISCOVERY);
    assert_eq!(domain["config"]["roles_key"], "roles");
    assert!(authc["basic_internal_auth_domain"].is_object());
    assert!(authc.get("jwt_auth_domain").is_none());
    assert!(!got.1.contains("signing_key"), "there is no key to redact");
}
