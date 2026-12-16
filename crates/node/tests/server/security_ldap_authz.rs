//! Directory roles for users that a token authenticated (docs/specs/security-parity,
//! slice 11b, ADR 0143), against the fake directory, with the PyJWT-minted tokens.

use crate::ldap_fake::{Directory, entry, start};
use crate::security_authn::{ADMIN, API, Rig, call, rig_full};
use crate::security_jwt::tokens;
use crate::security_ldap::{BASE, GROUPS, directory, settings};

use oss_blob::Emulator;
use oss_coordinator::security::Rules;
use oss_node::security_jwt::Key;
use oss_node::security_ldap_authz::{AuthzSettings, Kind};
use oss_node::security_setting::{JwtSettings, Keys};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering;

const AUTHINFO: &str = "/_plugins/_security/authinfo";

fn jwt() -> JwtSettings {
    let secret = tokens()["hs_secret"].as_str().expect("secret").to_owned();
    JwtSettings {
        keys: Keys::Fixed(Key::secret(&secret).expect("key")),
        rules: Rules {
            roles_key: Some("roles".to_owned()),
            issuer: Some("issuer-a".to_owned()),
            audience: Some("aud-a".to_owned()),
            ..Rules::default()
        },
    }
}

/// The fake directory with `jwt-user` in group `readers`.
fn with_token_user() -> Arc<Directory> {
    let d = directory();
    let dn = format!("uid=jwt-user,{BASE}");
    let mut e = d.entries.lock().expect("lock");
    e.push(entry(&dn, &[("uid", &["jwt-user"])]));
    e.push(entry(
        &format!("cn=readers,{GROUPS}"),
        &[("cn", &["readers"]), ("member", &[&dn])],
    ));
    drop(e);
    d
}

fn rigged(dir: &Arc<Directory>, kinds: Vec<Kind>, skip: &[&str]) -> Rig {
    let port = start(dir);
    let mut s = settings(port);
    s.authz = Some(AuthzSettings {
        kinds,
        ttl_millis: 60_000,
        skip_users: skip.iter().map(|n| (*n).to_owned()).collect(),
    });
    rig_full(
        Arc::new(Emulator::new(1 << 28, 5)),
        Some(jwt()),
        Some(s),
        |settings, _| {
            let now: oss_node::security_jwt::WallClock = Arc::new(|| 1_800_000_000);
            let fetch: oss_node::security_fetch::Fetch = Arc::new(|_| Err("none".to_owned()));
            oss_node::security_auth::domain(settings, &fetch, &now, false)
        },
    )
}

fn roles(r: &Rig) -> Value {
    let bearer = format!(
        "raw:Bearer {}",
        tokens()["valid"]["HS256"].as_str().expect("token")
    );
    let (status, body) = call(r, Some(&bearer), "GET", AUTHINFO, None);
    assert_eq!(status, 200, "{body}");
    serde_json::from_str::<Value>(&body).expect("json")["backend_roles"].clone()
}

// AC-34
#[test]
fn a_token_user_gets_its_directory_roles_after_its_own_once_per_ttl() {
    let dir = with_token_user();
    let r = rigged(&dir, vec![Kind::Jwt], &[]);
    let asked = || dir.connections.load(Ordering::SeqCst);
    assert_eq!(roles(&r), json!(["analyst", "readers"]));
    assert_eq!(roles(&r), json!(["analyst", "readers"]));
    assert_eq!(asked(), 1, "the second request is answered from memory");
    r.now.fetch_add(61_000, Ordering::SeqCst);
    assert_eq!(roles(&r), json!(["analyst", "readers"]));
    assert_eq!(asked(), 2, "past the TTL the name is looked up again");
    let flushed = call(&r, Some(ADMIN), "DELETE", &format!("{API}/cache"), None);
    assert_eq!(flushed.0, 200);
    roles(&r);
    assert_eq!(asked(), 3, "a flush is not answered from memory");
    // A name the directory does not know keeps its own roles, and is remembered too.
    dir.entries
        .lock()
        .expect("lock")
        .retain(|e| !e.dn.contains("jwt-user"));
    r.now.fetch_add(61_000, Ordering::SeqCst);
    assert_eq!(roles(&r), json!(["analyst"]));
    assert_eq!(roles(&r), json!(["analyst"]));
    assert_eq!(asked(), 4);
}

// AC-34
#[test]
fn skipped_names_and_domains_not_listed_are_never_looked_up() {
    for (kinds, skip) in [
        (vec![Kind::Cert, Kind::Proxy], vec![]),
        (vec![Kind::Jwt], vec!["jwt-*"]),
    ] {
        let dir = with_token_user();
        let r = rigged(&dir, kinds, &skip);
        assert_eq!(roles(&r), json!(["analyst"]));
        assert_eq!(dir.connections.load(Ordering::SeqCst), 0);
    }
}

// AC-35
#[test]
fn an_unreachable_directory_serves_the_last_roles_and_pauses_every_lookup() {
    let dir = with_token_user();
    let r = rigged(&dir, vec![Kind::Jwt], &[]);
    assert_eq!(roles(&r), json!(["analyst", "readers"]));
    dir.garbage.store(true, Ordering::SeqCst);
    // Past the TTL, within twice it: the refresh fails and the last roles are served.
    r.now.fetch_add(61_000, Ordering::SeqCst);
    assert_eq!(roles(&r), json!(["analyst", "readers"]));
    let after_failure = dir.connections.load(Ordering::SeqCst);
    // The breaker is open: no lookup for 10 s, and the last roles still serve.
    assert_eq!(roles(&r), json!(["analyst", "readers"]));
    assert_eq!(dir.connections.load(Ordering::SeqCst), after_failure);
    // Past twice the TTL nothing is served from memory, but authentication is unaffected.
    r.now.fetch_add(70_000, Ordering::SeqCst);
    assert_eq!(roles(&r), json!(["analyst"]));
    dir.garbage.store(false, Ordering::SeqCst);
    r.now.fetch_add(11_000, Ordering::SeqCst);
    assert_eq!(roles(&r), json!(["analyst", "readers"]));
}
