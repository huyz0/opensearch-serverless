//! LDAP authentication (docs/specs/security-complete/SPEC.md, slice 7a,
//! ADR 0094) against a fake directory on a loopback port.

use crate::ldap_fake::{Directory, entry, start};
use crate::security_authn::{ADMIN, API, Rig, call, make_user, rig_full};

use oss_blob::Emulator;
use oss_node::security_ldap::{Address, LdapSettings};
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const AUTHINFO: &str = "/_plugins/_security/authinfo";
pub(crate) const BASE: &str = "ou=people,dc=example,dc=org";
pub(crate) const GROUPS: &str = "ou=groups,dc=example,dc=org";

pub(crate) fn settings(port: u16) -> LdapSettings {
    LdapSettings {
        addresses: vec![Address {
            tls: false,
            starttls: false,
            host: "127.0.0.1".to_owned(),
            port,
        }],
        bind_dn: Some("cn=svc,dc=example,dc=org".to_owned()),
        bind_password: "svc-secret".to_owned(),
        user_base: BASE.to_owned(),
        user_search: "(uid={0})".to_owned(),
        username_attribute: "uid".to_owned(),
        role_base: Some(GROUPS.to_owned()),
        role_search: "(member={0})".to_owned(),
        role_name: "cn".to_owned(),
        user_role_attribute: None,
        nested_depth: 0,
        authz: None,
        ca: Vec::new(),
    }
}

pub(crate) fn alice_dn() -> String {
    format!("uid=alice,{BASE}")
}

pub(crate) fn directory() -> Arc<Directory> {
    let d = Arc::new(Directory::default());
    {
        let mut e = d.entries.lock().expect("lock");
        e.push(entry(
            &alice_dn(),
            &[("uid", &["alice"]), ("mail", &["alice@example.org"])],
        ));
        e.push(entry(&format!("uid=bob,{BASE}"), &[("uid", &["bob"])]));
        e.push(entry(
            &format!("cn=analysts,{GROUPS}"),
            &[("cn", &["analysts"]), ("member", &[&alice_dn()])],
        ));
        e.push(entry(
            &format!("cn=ops,{GROUPS}"),
            &[("cn", &["ops"]), ("member", &[&format!("uid=bob,{BASE}")])],
        ));
        let mut p = d.passwords.lock().expect("lock");
        p.push((
            "cn=svc,dc=example,dc=org".to_owned(),
            "svc-secret".to_owned(),
        ));
        p.push((alice_dn(), "alice-pw".to_owned()));
        p.push((format!("uid=bob,{BASE}"), "bob-pw".to_owned()));
    }
    d
}

pub(crate) struct Rigged {
    pub(crate) rig: Rig,
    pub(crate) dir: Arc<Directory>,
    pub(crate) port: u16,
}

pub(crate) fn rigged_with(dir: Arc<Directory>, change: impl FnOnce(&mut LdapSettings)) -> Rigged {
    let port = start(&dir);
    let mut s = settings(port);
    change(&mut s);
    let rig = rig_full(
        Arc::new(Emulator::new(1 << 28, 5)),
        None,
        Some(s),
        |_, _| unreachable!("no token domain"),
    );
    Rigged { rig, dir, port }
}

fn rigged() -> Rigged {
    rigged_with(directory(), |_| {})
}

pub(crate) fn as_user(r: &Rigged, user: &str, password: &str) -> (u16, String) {
    // Each request lands in its own throttle window.
    r.rig.now.fetch_add(11_000, Ordering::SeqCst);
    call(
        &r.rig,
        Some(&format!("{user}:{password}")),
        "GET",
        AUTHINFO,
        None,
    )
}

fn unauthorized() -> (u16, String) {
    (401, "Unauthorized".to_owned())
}

pub(crate) fn json(text: &str) -> Value {
    serde_json::from_str(text).expect("json")
}

// AC-32
#[test]
fn a_directory_user_authenticates_with_its_groups_as_roles() {
    let r = rigged();
    let got = as_user(&r, "alice", "alice-pw");
    assert_eq!(got.0, 200, "{got:?}");
    let body = json(&got.1);
    assert_eq!(body["user_name"], "alice");
    assert_eq!(body["backend_roles"], serde_json::json!(["analysts"]));
    assert_eq!(
        body["roles"],
        serde_json::json!([]),
        "nothing maps analysts yet"
    );
    let map = call(
        &r.rig,
        Some(ADMIN),
        "PUT",
        &format!("{API}/rolesmapping/all_access"),
        Some(r#"{"backend_roles":["analysts"]}"#),
    );
    assert!(map.0 == 200 || map.0 == 201, "{map:?}");
    r.rig.now.fetch_add(30_000, Ordering::SeqCst);
    let mapped = json(&as_user(&r, "alice", "alice-pw").1);
    assert_eq!(mapped["roles"], serde_json::json!(["all_access"]));
    let bob = json(&as_user(&r, "bob", "bob-pw").1);
    assert_eq!(bob["backend_roles"], serde_json::json!(["ops"]));
    assert_eq!(
        bob["roles"],
        serde_json::json!([]),
        "the mapping is analysts only"
    );
}

// AC-32
#[test]
fn the_username_attribute_names_the_user() {
    let r = rigged_with(directory(), |s| {
        s.user_search = "(mail={0})".to_owned();
    });
    let got = as_user(&r, "alice@example.org", "alice-pw");
    assert_eq!(got.0, 200, "{got:?}");
    assert_eq!(json(&got.1)["user_name"], "alice");
}

// AC-33
#[test]
fn a_wrong_password_is_401() {
    let r = rigged();
    assert_eq!(as_user(&r, "alice", "nope"), unauthorized());
    assert_eq!(as_user(&r, "alice", "bob-pw"), unauthorized());
}

// AC-33
#[test]
fn an_unknown_user_is_401() {
    let r = rigged();
    assert_eq!(as_user(&r, "mallory", "alice-pw"), unauthorized());
}

// AC-33
#[test]
fn an_empty_password_makes_no_call() {
    let r = rigged();
    assert_eq!(as_user(&r, "alice", ""), unauthorized());
    assert_eq!(r.dir.connections.load(Ordering::SeqCst), 0);
}

// AC-33
#[test]
fn a_search_matching_two_entries_is_401() {
    let d = directory();
    d.entries
        .lock()
        .expect("lock")
        .push(entry(&format!("uid=alice2,{BASE}"), &[("uid", &["alice"])]));
    d.passwords
        .lock()
        .expect("lock")
        .push((format!("uid=alice2,{BASE}"), "alice-pw".to_owned()));
    let r = rigged_with(d, |_| {});
    assert_eq!(as_user(&r, "alice", "alice-pw"), unauthorized());
}

// AC-33
#[test]
fn an_unreachable_directory_is_401() {
    let r = rigged_with(directory(), |s| s.addresses[0].port = 1);
    assert_eq!(as_user(&r, "alice", "alice-pw"), unauthorized());
    // Stored users and the administrator are unaffected.
    assert_eq!(call(&r.rig, Some(ADMIN), "GET", AUTHINFO, None).0, 200);
}

// AC-33
#[test]
fn a_garbled_answer_is_401() {
    let r = rigged();
    r.dir.garbage.store(true, Ordering::SeqCst);
    assert_eq!(as_user(&r, "alice", "alice-pw"), unauthorized());
}

// AC-34
#[test]
fn a_login_name_cannot_change_the_filter() {
    let r = rigged();
    for name in ["*", "*)(uid=*", "alice)(uid=*", "alice)(|(uid=*", "\\2a"] {
        assert_eq!(as_user(&r, name, "alice-pw"), unauthorized(), "{name}");
    }
}

// AC-34
#[test]
fn a_dn_cannot_change_the_role_filter() {
    let d = directory();
    let odd = format!("cn=Smith (Jr)*,{BASE}");
    d.entries
        .lock()
        .expect("lock")
        .push(entry(&odd, &[("uid", &["smith"])]));
    d.entries.lock().expect("lock").push(entry(
        &format!("cn=jr,{GROUPS}"),
        &[("cn", &["jr"]), ("member", &[&odd])],
    ));
    d.entries.lock().expect("lock").push(entry(
        &format!("cn=everyone,{GROUPS}"),
        &[("cn", &["everyone"]), ("member", &[&alice_dn()])],
    ));
    d.passwords
        .lock()
        .expect("lock")
        .push((odd, "smith-pw".to_owned()));
    let r = rigged_with(d, |_| {});
    let got = as_user(&r, "smith", "smith-pw");
    assert_eq!(got.0, 200, "{got:?}");
    assert_eq!(
        json(&got.1)["backend_roles"],
        serde_json::json!(["jr"]),
        "the DN is a literal, so it finds its own group and no other"
    );
}

// AC-35
#[test]
fn a_stored_user_never_reaches_the_directory() {
    let r = rigged();
    make_user(&r.rig, "alice", "Zz9!longEnough");
    assert_eq!(
        as_user(&r, "alice", "alice-pw"),
        unauthorized(),
        "the directory's password does not work"
    );
    assert_eq!(as_user(&r, "alice", "Zz9!longEnough").0, 200);
    assert_eq!(as_user(&r, "admin", "Adm1n!Password").0, 200);
    assert_eq!(as_user(&r, "admin", "alice-pw"), unauthorized());
    assert_eq!(r.dir.connections.load(Ordering::SeqCst), 0);
}

// AC-35
#[test]
fn a_directory_name_that_a_stored_user_holds_is_refused() {
    let d = directory();
    let admin = format!("uid=root,{BASE}");
    d.entries
        .lock()
        .expect("lock")
        .push(entry(&admin, &[("uid", &["root"]), ("cn", &["admin"])]));
    d.passwords
        .lock()
        .expect("lock")
        .push((admin, "root-pw".to_owned()));
    let r = rigged_with(d, |s| s.username_attribute = "cn".to_owned());
    assert_eq!(as_user(&r, "root", "root-pw"), unauthorized());
}

// docs/specs/security-parity AC-14
#[test]
fn a_flush_makes_a_remembered_directory_login_ask_again() {
    let r = rigged();
    assert_eq!(as_user(&r, "alice", "alice-pw").0, 200);
    assert_eq!(as_user(&r, "alice", "alice-pw").0, 200);
    let asked = || r.dir.connections.load(Ordering::SeqCst);
    assert_eq!(asked(), 1, "the second login was remembered");
    let flush = |path: &str| {
        call(
            &r.rig,
            Some(ADMIN),
            "DELETE",
            &format!("{API}/{path}"),
            None,
        )
        .0
    };
    assert_eq!(flush("cache/user/alice"), 200);
    assert_eq!(as_user(&r, "alice", "alice-pw").0, 200);
    assert_eq!(asked(), 2, "a per-user flush is not answered from memory");
    assert_eq!(as_user(&r, "alice", "alice-pw").0, 200);
    assert_eq!(asked(), 2, "remembered again");
    assert_eq!(flush("cache"), 200);
    assert_eq!(as_user(&r, "alice", "alice-pw").0, 200);
    assert_eq!(asked(), 3, "the whole-cache flush too");
}

// AC-36
#[test]
fn a_pass_is_remembered_by_a_keyed_hash() {
    let r = rigged();
    assert_eq!(as_user(&r, "alice", "alice-pw").0, 200);
    let connections = r.dir.connections.load(Ordering::SeqCst);
    assert_eq!(connections, 1, "one connection a login");
    assert_eq!(as_user(&r, "alice", "alice-pw").0, 200);
    assert_eq!(
        r.dir.connections.load(Ordering::SeqCst),
        connections,
        "the pass was remembered"
    );
    // Another password is checked, and wrong.
    assert_eq!(as_user(&r, "alice", "other"), unauthorized());
    assert_eq!(r.dir.connections.load(Ordering::SeqCst), connections + 1);
    // After a minute the directory is asked again.
    r.rig.now.fetch_add(60_000, Ordering::SeqCst);
    assert_eq!(as_user(&r, "alice", "alice-pw").0, 200);
    assert_eq!(r.dir.connections.load(Ordering::SeqCst), connections + 2);
}

// AC-36
#[test]
fn a_slow_directory_is_cut_off() {
    let r = rigged();
    *r.dir.delay.lock().expect("lock") = Duration::from_secs(7);
    let started = Instant::now();
    assert_eq!(as_user(&r, "alice", "alice-pw"), unauthorized());
    let took = started.elapsed();
    assert!(
        took >= Duration::from_secs(4) && took < Duration::from_secs(7),
        "{took:?}"
    );
}

// AC-36
#[test]
fn an_oversized_answer_is_refused() {
    let r = rigged();
    r.dir.pad.store(70 * 1024, Ordering::SeqCst);
    assert_eq!(as_user(&r, "alice", "alice-pw"), unauthorized());
}

// AC-36
#[test]
fn roles_are_capped() {
    let d = directory();
    for i in 0..150 {
        d.entries.lock().expect("lock").push(entry(
            &format!("cn=g{i},{GROUPS}"),
            &[("cn", &[&format!("g{i}")]), ("member", &[&alice_dn()])],
        ));
    }
    let r = rigged_with(d, |_| {});
    let got = as_user(&r, "alice", "alice-pw");
    assert_eq!(got.0, 200, "{got:?}");
    assert_eq!(
        json(&got.1)["backend_roles"]
            .as_array()
            .expect("array")
            .len(),
        100
    );
}

// AC-37
#[test]
fn securityconfig_lists_the_ldap_domain_without_its_password() {
    let r = rigged();
    r.rig.now.fetch_add(11_000, Ordering::SeqCst);
    let got = call(
        &r.rig,
        Some(ADMIN),
        "GET",
        &format!("{API}/securityconfig"),
        None,
    );
    assert_eq!(got.0, 200, "{got:?}");
    assert!(!got.1.contains("svc-secret"));
    let v = json(&got.1);
    let ldap = &v["config"]["dynamic"]["authc"]["ldap"]["authentication_backend"];
    assert_eq!(ldap["type"], "ldap");
    assert_eq!(ldap["config"]["password"], "******");
    assert_eq!(ldap["config"]["userbase"], BASE);
    assert_eq!(ldap["config"]["enable_ssl"], false);
    assert!(v["config"]["dynamic"]["authc"]["basic_internal_auth_domain"].is_object());
}

// AC-36
#[test]
fn a_directory_that_drips_bytes_is_cut_off_at_the_deadline() {
    let r = rigged();
    r.dir.drip_ms.store(700, Ordering::SeqCst);
    let started = Instant::now();
    assert_eq!(as_user(&r, "alice", "alice-pw"), unauthorized());
    let took = started.elapsed();
    assert!(
        took >= Duration::from_secs(4) && took < Duration::from_secs(7),
        "{took:?}"
    );
}

/// `Basic` credentials as a header value.
// ARITH: at most three bytes a chunk, so every shift is below 32.
#[allow(clippy::arithmetic_side_effects)]
fn basic(user: &str, password: &str) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let raw = format!("{user}:{password}").into_bytes();
    let mut out = String::from("Basic ");
    for chunk in raw.chunks(3) {
        let n = chunk.iter().fold(0u32, |a, b| (a << 8) | u32::from(*b)) << (8 * (3 - chunk.len()));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

// AC-38
#[test]
fn a_hung_directory_does_not_take_the_slots_of_stored_users() {
    use oss_node::security_auth::{Authenticator, Refusal};
    let r = rigged();
    *r.dir.delay.lock().expect("lock") = Duration::from_secs(4);
    let auth = Authenticator::new(Arc::clone(&r.rig.state), Arc::clone(&r.rig.clock))
        .with_directory(oss_node::security_ldap::Ldap::new(settings(r.port)).expect("settings"));
    let admit = |user: &str, password: &str| auth.admit_identity(Some(&basic(user, password)));
    std::thread::scope(|scope| {
        for i in 0..4 {
            let admit = &admit;
            scope.spawn(move || admit(&format!("hung{i}"), "pw"));
        }
        // Each hung login holds its slot once the directory has its connection.
        let deadline = Instant::now() + Duration::from_secs(10);
        while r.dir.connections.load(Ordering::SeqCst) < 4 {
            assert!(
                Instant::now() < deadline,
                "the hung logins never reached the directory"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        // A fifth directory login is refused at once, and a stored user still gets in.
        assert_eq!(admit("fifth", "pw").err(), Some(Refusal::Throttled));
        assert_eq!(
            r.dir.connections.load(Ordering::SeqCst),
            4,
            "refused before connecting"
        );
        assert!(admit("admin", "Adm1n!Password").is_ok());
    });
}
