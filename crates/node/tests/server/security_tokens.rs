//! On-behalf-of and API tokens (docs/specs/security-parity/SPEC.md, slice 14).

use crate::security_stored_config::{ADMIN, Rig, call, rig_with, settings};

use std::sync::Arc;
use std::time::Duration;

use oss_blob::BlobStore as _;
use oss_node::security_jwt::{WallClock, wall_secs};
use oss_node::security_tokens::Obo;
use serde_json::Value;

const KEY: &str =
    "q83vEjRWeJq83vEjRWeJq83vEjRWeJq83vEjRWeJq83vEjRWeJq83vEjRWeJq83vEjRWeJq83vEjRWeJq83vEjRWeJ";
const OTHER: &str =
    "ZXhhbXBsZS1vdGhlci1rZXktZXhhbXBsZS1vdGhlci1rZXktZXhhbXBsZS1vdGhlci1rZXktZXhhbXBsZS1vdGhlcg==";
const USER: &str = "alice:Zz9!longEnough";

fn obo(previous: Option<&str>) -> Arc<Obo> {
    let now: WallClock = Arc::new(wall_secs);
    Arc::new(Obo::new(KEY, previous, now, None).expect("key"))
}

fn rig() -> Rig {
    rig_with(Some(obo(None)))
}

fn alice(r: &Rig) {
    let put = call(
        r,
        ADMIN,
        "PUT",
        "/internalusers/alice",
        Some(r#"{"password":"Zz9!longEnough","backend_roles":["ops"]}"#),
    );
    assert!(put.0 == 200 || put.0 == 201, "{put:?}");
}

fn bearer(token: &str) -> String {
    format!("raw:Bearer {token}")
}

fn json(text: &str) -> Value {
    serde_json::from_str(text).expect("json")
}

fn mint(r: &Rig, body: Option<&str>) -> (u16, Value) {
    let got = call(r, USER, "POST", "/generateonbehalfoftoken", body);
    (got.0, json(&got.1))
}

// docs/specs/security-parity AC-45
#[test]
fn an_on_behalf_of_token_acts_as_the_user_with_the_roles_it_was_minted_with() {
    let r = rig();
    alice(&r);
    let (status, body) = mint(&r, Some(r#"{"description":"x","durationSeconds":60}"#));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["durationSeconds"], 60);
    let token = body["authenticationToken"].as_str().expect("token");
    let who = call(&r, &bearer(token), "GET", "/account", None);
    assert_eq!(who.0, 200, "{}", who.1);
    let who = json(&who.1);
    assert_eq!(who["user_name"], "alice");
    assert_eq!(who["backend_roles"], serde_json::json!(["ops"]));
}

// docs/specs/security-parity AC-45
#[test]
fn the_lifetime_is_bounded_and_defaults_to_five_minutes() {
    let r = rig();
    alice(&r);
    assert_eq!(mint(&r, None).1["durationSeconds"], 300);
    for bad in [
        r#"{"durationSeconds":601}"#,
        r#"{"durationSeconds":0}"#,
        r#"{"unknown":1}"#,
    ] {
        assert_eq!(mint(&r, Some(bad)).0, 400, "{bad}");
    }
}

// docs/specs/security-parity AC-46
#[test]
fn a_token_signed_with_another_key_or_altered_is_refused_and_a_previous_key_still_works() {
    let r = rig();
    alice(&r);
    let token = mint(&r, None).1["authenticationToken"]
        .as_str()
        .expect("t")
        .to_owned();
    let mut altered = token.clone();
    altered.push('x');
    assert_eq!(call(&r, &bearer(&altered), "GET", "/account", None).0, 401);
    let now: WallClock = Arc::new(wall_secs);
    let stranger = Obo::new(OTHER, None, now, None).expect("key");
    let forged = stranger.mint("alice", &["ops".to_owned()], 60, wall_secs());
    assert_eq!(call(&r, &bearer(&forged), "GET", "/account", None).0, 401);
    // A node rotated to a new key still accepts the old one while it is named.
    let rotated = rig_with(Some(obo_with(OTHER, Some(KEY))));
    alice(&rotated);
    assert_eq!(
        call(&rotated, &bearer(&token), "GET", "/account", None).0,
        200
    );
}

// docs/specs/live-branches AC-48
#[test]
fn an_on_behalf_of_token_admits_only_on_the_deployment_that_minted_it() {
    let now: WallClock = Arc::new(wall_secs);
    let source = Obo::new(KEY, None, Arc::clone(&now), None).expect("key");
    let dev = Obo::new(KEY, None, Arc::clone(&now), Some("main/dev")).expect("key");
    let other = Obo::new(KEY, None, now, Some("main/other")).expect("key");
    let roles = ["ops".to_owned()];
    let from_source = source.mint("alice", &roles, 60, wall_secs());
    let from_dev = dev.mint("alice", &roles, 60, wall_secs());
    assert!(source.verify(&from_source).is_some());
    assert!(dev.verify(&from_dev).is_some());
    assert!(dev.verify(&from_source).is_none());
    assert!(source.verify(&from_dev).is_none());
    assert!(other.verify(&from_dev).is_none());
}

fn obo_with(current: &str, previous: Option<&str>) -> Arc<Obo> {
    let now: WallClock = Arc::new(wall_secs);
    Arc::new(Obo::new(current, previous, now, None).expect("key"))
}

// docs/specs/security-parity AC-46
#[test]
fn a_key_that_is_too_short_or_not_base64_is_refused_at_start() {
    let now: WallClock = Arc::new(wall_secs);
    assert!(Obo::new("c2hvcnQ=", None, Arc::clone(&now), None).is_err());
    assert!(Obo::new("!!!", None, Arc::clone(&now), None).is_err());
    assert!(Obo::new(KEY, Some("c2hvcnQ="), now, None).is_err());
}

// docs/specs/security-parity AC-47
#[test]
fn a_token_cannot_mint_a_token_and_the_static_administrator_has_nothing_to_delegate() {
    let r = rig();
    alice(&r);
    let token = mint(&r, None).1["authenticationToken"]
        .as_str()
        .expect("t")
        .to_owned();
    let again = call(
        &r,
        &bearer(&token),
        "POST",
        "/generateonbehalfoftoken",
        None,
    );
    assert_eq!(again.0, 403, "{}", again.1);
    let admin = call(&r, ADMIN, "POST", "/generateonbehalfoftoken", None);
    assert_eq!(admin.0, 400, "{}", admin.1);
}

// docs/specs/security-parity AC-48
#[test]
fn the_cluster_setting_switches_on_behalf_of_tokens_off_live() {
    let r = rig();
    alice(&r);
    let token = mint(&r, None).1["authenticationToken"]
        .as_str()
        .expect("t")
        .to_owned();
    r.runtime.apply(&settings(&[(
        "plugins.security.authcz.on_behalf_of.enabled",
        "false",
    )]));
    assert_eq!(mint(&r, None).0, 400);
    assert_eq!(call(&r, &bearer(&token), "GET", "/account", None).0, 401);
    r.runtime.apply(&settings(&[]));
    assert_eq!(call(&r, &bearer(&token), "GET", "/account", None).0, 200);
}

// docs/specs/security-parity AC-48
#[test]
fn without_a_key_the_endpoint_is_not_enabled() {
    let r = rig_with(None);
    alice(&r);
    let got = call(&r, USER, "POST", "/generateonbehalfoftoken", None);
    assert_eq!(got.0, 400, "{}", got.1);
}

fn create(r: &Rig, body: &str) -> (u16, Value) {
    let got = call(r, ADMIN, "POST", "/apitokens", Some(body));
    (got.0, json(&got.1))
}

// docs/specs/security-parity AC-49
#[test]
fn an_api_token_is_shown_once_and_acts_with_its_roles_on_every_request() {
    let r = rig();
    let (status, made) = create(&r, r#"{"name":"ci","roles":["ci-role"]}"#);
    assert_eq!(status, 200, "{made}");
    let token = made["token"].as_str().expect("token").to_owned();
    assert!(token.starts_with("ost_"));
    let id = made["id"].as_str().expect("id").to_owned();
    let who = call(&r, &bearer(&token), "GET", "/account", None);
    assert_eq!(who.0, 200, "{}", who.1);
    let who = json(&who.1);
    assert_eq!(who["user_name"], format!("api_token:{id}"));
    assert_eq!(who["backend_roles"], serde_json::json!(["ci-role"]));
    // The list never shows a secret or a hash.
    let list = call(&r, ADMIN, "GET", "/apitokens", None);
    assert_eq!(list.0, 200);
    assert!(
        !list.1.contains(&token) && !list.1.contains("hash"),
        "{}",
        list.1
    );
    assert!(list.1.contains(&id) && list.1.contains("\"ci\""));
    // The stored document holds the hash, not the secret.
    let secret = token.rsplit('_').next().expect("secret").to_owned();
    let mut keys = Vec::new();
    // LIST: a test inspecting what the store holds, after the requests under test.
    r.store
        .list_prefix("", None, 1000, &mut |k, _| keys.push(k.to_owned()))
        .unwrap();
    let mut buf = [0u8; 4096];
    for key in keys {
        let mut bytes = Vec::new();
        let mut sink = |c: &[u8]| {
            bytes.extend_from_slice(c);
            Ok(())
        };
        let _ = r
            .store
            .get(&key, oss_blob::ByteRange::Full, &mut buf, &mut sink);
        assert!(!String::from_utf8_lossy(&bytes).contains(&secret), "{key}");
    }
}

// docs/specs/security-parity AC-49
#[test]
fn a_wrong_secret_an_unknown_id_and_an_expired_token_are_refused() {
    let r = rig();
    let (_, made) = create(&r, r#"{"name":"short","roles":["x"],"expiration":50}"#);
    let token = made["token"].as_str().expect("t").to_owned();
    let id = made["id"].as_str().expect("id").to_owned();
    let wrong = format!("ost_{id}_{}", "0".repeat(64));
    let unknown = format!("ost_{}_{}", "f".repeat(16), "0".repeat(64));
    for t in [wrong.as_str(), unknown.as_str(), "ost_garbage"] {
        assert_eq!(call(&r, &bearer(t), "GET", "/account", None).0, 401, "{t}");
    }
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(call(&r, &bearer(&token), "GET", "/account", None).0, 401);
}

// docs/specs/security-parity AC-50
#[test]
fn revoking_a_token_ends_it_and_a_second_revoke_finds_nothing() {
    let r = rig();
    let (_, made) = create(&r, r#"{"name":"ci","roles":["x"]}"#);
    let token = made["token"].as_str().expect("t").to_owned();
    let id = made["id"].as_str().expect("id").to_owned();
    assert_eq!(call(&r, &bearer(&token), "GET", "/account", None).0, 200);
    let gone = call(&r, ADMIN, "DELETE", &format!("/apitokens/{id}"), None);
    assert_eq!(gone.0, 200, "{}", gone.1);
    assert_eq!(call(&r, &bearer(&token), "GET", "/account", None).0, 401);
    let again = call(&r, ADMIN, "DELETE", &format!("/apitokens/{id}"), None);
    assert_eq!(again.0, 404);
    assert_eq!(call(&r, ADMIN, "DELETE", "/apitokens/nope", None).0, 400);
}

// docs/specs/security-parity AC-50
#[test]
fn only_an_administrator_manages_tokens_and_a_token_cannot_carry_administrator_access() {
    let r = rig();
    alice(&r);
    assert_eq!(call(&r, USER, "GET", "/apitokens", None).0, 403);
    assert_eq!(
        call(&r, USER, "POST", "/apitokens", Some(r#"{"name":"x"}"#)).0,
        403
    );
    let map = call(
        &r,
        ADMIN,
        "PUT",
        "/rolesmapping/all_access",
        Some(r#"{"backend_roles":["boss"]}"#),
    );
    assert!(map.0 == 200 || map.0 == 201, "{map:?}");
    let grabbing = create(&r, r#"{"name":"x","roles":["boss"]}"#);
    assert_eq!(grabbing.0, 400, "{}", grabbing.1);
}

// docs/specs/security-parity AC-51
#[test]
fn what_stock_sends_that_this_server_would_ignore_is_refused() {
    let r = rig();
    for body in [
        r#"{"name":"x","cluster_permissions":"cluster:monitor/health"}"#,
        r#"{"name":"x","index_permissions":[{"index_pattern":["docs"]}]}"#,
        r#"{"name":"x","index_permissions":[{"index_pattern":["d"],"allowed_actions":["read"],"dls":"{}"}]}"#,
        r#"{"name":"x","expiration":1000,"duration_seconds":1}"#,
        r#"{}"#,
    ] {
        assert_eq!(create(&r, body).0, 400, "{body}");
    }
}

// docs/specs/security-parity AC-51
#[test]
fn bad_tokens_throttle_by_their_id_and_never_lock_out_another_tokens_holder() {
    let r = rig();
    let (_, made) = create(&r, r#"{"name":"ci","roles":["x"]}"#);
    let token = made["token"].as_str().expect("t").to_owned();
    let id = made["id"].as_str().expect("id").to_owned();
    let wrong = bearer(&format!("ost_{id}_{}", "1".repeat(64)));
    let stranger = bearer(&format!("ost_{}_{}", "e".repeat(16), "1".repeat(64)));
    for _ in 0..8 {
        call(&r, &stranger, "GET", "/account", None);
    }
    // Other bearers' failures do not block this token.
    assert_eq!(call(&r, &bearer(&token), "GET", "/account", None).0, 200);
    for _ in 0..8 {
        call(&r, &wrong, "GET", "/account", None);
    }
    assert_eq!(call(&r, &wrong, "GET", "/account", None).0, 429);
    assert_eq!(call(&r, &stranger, "GET", "/account", None).0, 429);
}

// docs/specs/security-parity AC-52
#[test]
fn tokens_cost_no_request_to_present_and_no_more_than_one_marker_to_refresh() {
    use oss_blob::S3Op;
    use std::sync::atomic::Ordering;
    let r = rig();
    let mut last = String::new();
    for i in 0..30 {
        let (status, made) = create(&r, &format!(r#"{{"name":"t{i}","roles":["x"]}}"#));
        assert_eq!(status, 200, "{made}");
        last = made["token"].as_str().expect("t").to_owned();
    }
    let gets = |r: &Rig| r.store.meter().count(S3Op::Get);
    assert_eq!(call(&r, &bearer(&last), "GET", "/account", None).0, 200);
    let held = gets(&r);
    for _ in 0..50 {
        call(&r, &bearer(&last), "GET", "/account", None);
    }
    assert_eq!(gets(&r), held, "presenting a token reads nothing");
    r.now.fetch_add(
        crate::security_stored_config::INTERVAL + 1,
        Ordering::SeqCst,
    );
    let before = gets(&r);
    call(&r, &bearer(&last), "GET", "/account", None);
    assert_eq!(
        gets(&r) - before,
        6,
        "thirty tokens add no marker: five sets and the settings set"
    );
}
