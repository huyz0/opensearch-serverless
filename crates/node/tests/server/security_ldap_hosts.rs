//! LDAP logins over StartTLS, across several hosts, with nested groups and roles from an
//! attribute of the user entry (docs/specs/security-parity, slice 11a, ADR 0142), against the
//! fake directory.

use crate::ldap_fake::{Directory, entry, start};
use crate::security_ldap::{BASE, GROUPS, Rigged, alice_dn, as_user, directory, json, rigged_with};

use oss_node::security_ldap::Address;
use serde_json::{Value, json as j};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// The backend roles of alice's login, past the minute a pass is remembered.
fn roles(r: &Rigged) -> (u16, Value) {
    r.rig.now.fetch_add(61_000, Ordering::SeqCst);
    let (status, body) = as_user(r, "alice", "alice-pw");
    let v = if status == 200 {
        json(&body)["backend_roles"].clone()
    } else {
        Value::Null
    };
    (status, v)
}

fn host(port: u16, starttls: bool) -> Address {
    Address {
        tls: false,
        starttls,
        host: "127.0.0.1".to_owned(),
        port,
    }
}

/// A server TLS setting for 127.0.0.1, and its certificate for the client to trust.
fn tls() -> (
    Arc<rustls::ServerConfig>,
    rustls::pki_types::CertificateDer<'static>,
) {
    let key = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).expect("cert");
    let cert = key.cert.der().clone();
    let private = rustls::pki_types::PrivateKeyDer::Pkcs8(key.key_pair.serialize_der().into());
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_no_client_auth()
        .with_single_cert(vec![cert.clone()], private)
        .expect("server config");
    (Arc::new(config), cert)
}

fn starttls_rig(dir: Arc<Directory>) -> Rigged {
    let (config, cert) = tls();
    *dir.starttls.lock().expect("lock") = Some(config);
    rigged_with(dir, move |s| {
        s.addresses[0].starttls = true;
        s.ca = vec![cert];
    })
}

// AC-30
#[test]
fn starttls_raises_the_connection_and_any_other_answer_fails_the_login() {
    let r = starttls_rig(directory());
    assert_eq!(roles(&r), (200, j!(["analysts"])));
    // A refused StartTLS never falls back to plain text.
    r.dir.starttls_code.store(2, Ordering::SeqCst);
    assert_eq!(roles(&r).0, 401);
    // Plain bytes after the answer reach the handshake and fail it.
    r.dir.starttls_code.store(0, Ordering::SeqCst);
    r.dir.starttls_inject.store(true, Ordering::SeqCst);
    assert_eq!(roles(&r).0, 401);
    // A directory with no StartTLS, asked for it, is never used in plain text.
    let plain = rigged_with(directory(), |s| s.addresses[0].starttls = true);
    assert_eq!(roles(&plain).0, 401);
    assert_eq!(
        plain.dir.binds.load(Ordering::SeqCst),
        0,
        "no bind in plain text"
    );
}

// AC-31
#[test]
fn a_login_moves_past_unreachable_busy_or_mute_hosts_but_never_past_an_answer() {
    let busy = directory();
    busy.busy.store(true, Ordering::SeqCst);
    let busy_port = start(&busy);
    let mute = Arc::new(Directory::default());
    mute.mute.store(true, Ordering::SeqCst);
    let mute_port = start(&mute);
    let r = rigged_with(directory(), |s| {
        let good = s.addresses[0].port;
        s.addresses = vec![host(1, false), host(busy_port, false), host(good, false)];
    });
    assert_eq!(roles(&r), (200, j!(["analysts"])));
    assert_eq!(
        busy.binds.load(Ordering::SeqCst),
        1,
        "only the service bind"
    );
    // A mute host gets its share of the deadline, and the next one still answers in time.
    let r = rigged_with(directory(), |s| {
        let good = s.addresses[0].port;
        s.addresses = vec![host(mute_port, false), host(good, false)];
    });
    let t = Instant::now();
    assert_eq!(roles(&r), (200, j!(["analysts"])));
    assert!(
        t.elapsed() < Duration::from_millis(4_500),
        "{:?}",
        t.elapsed()
    );
    // A wrong service password is an answer: the second host is not asked.
    let second = directory();
    let second_port = start(&second);
    let r = rigged_with(directory(), |s| {
        s.bind_password = "wrong".to_owned();
        s.addresses.push(host(second_port, false));
    });
    assert_eq!(roles(&r).0, 401);
    assert_eq!(second.connections.load(Ordering::SeqCst), 0);
    // So is a wrong user password.
    let r = rigged_with(directory(), |s| s.addresses.push(host(second_port, false)));
    assert_eq!(as_user(&r, "alice", "nope").0, 401);
    assert_eq!(second.connections.load(Ordering::SeqCst), 0);
}

fn nested_directory() -> Arc<Directory> {
    let d = directory();
    let g = |cn: &str| format!("cn={cn},{GROUPS}");
    let mut e = d.entries.lock().expect("lock");
    // analysts (alice's) is in readers, readers in staff, staff back in analysts: a cycle.
    e.retain(|x| x.dn != g("analysts"));
    e.push(entry(
        &g("analysts"),
        &[
            ("cn", &["analysts"]),
            ("member", &[&alice_dn(), &g("staff")]),
        ],
    ));
    e.push(entry(
        &g("readers"),
        &[("cn", &["readers"]), ("member", &[&g("analysts")])],
    ));
    e.push(entry(
        &g("staff"),
        &[("cn", &["staff"]), ("member", &[&g("readers")])],
    ));
    drop(e);
    d
}

// AC-32
#[test]
fn nested_groups_are_read_to_the_set_depth_and_a_cycle_ends() {
    let flat = rigged_with(nested_directory(), |_| {});
    assert_eq!(roles(&flat), (200, j!(["analysts"])));
    let one = rigged_with(nested_directory(), |s| s.nested_depth = 1);
    assert_eq!(roles(&one), (200, j!(["analysts", "readers"])));
    let deep = rigged_with(nested_directory(), |s| s.nested_depth = 8);
    assert_eq!(roles(&deep), (200, j!(["analysts", "readers", "staff"])));
}

// AC-33
#[test]
fn an_attribute_of_the_user_gives_roles_by_value_or_group_dn() {
    let d = directory();
    {
        let mut e = d.entries.lock().expect("lock");
        let alice = e.iter_mut().find(|x| x.dn == alice_dn()).expect("alice");
        alice.attrs.push((
            "memberOf".to_owned(),
            vec![
                format!("cn=admins,{GROUPS}"),
                "plain-role".to_owned(),
                format!("ou=teams,{BASE}"),
            ],
        ));
    }
    let r = rigged_with(Arc::clone(&d), |s| {
        s.user_role_attribute = Some("memberOf".to_owned());
        s.role_base = None;
    });
    assert_eq!(
        roles(&r),
        (
            200,
            j!(["admins", "plain-role", format!("ou=teams,{BASE}")])
        )
    );
    let both = rigged_with(Arc::clone(&d), |s| {
        s.user_role_attribute = Some("memberOf".to_owned())
    });
    assert_eq!(
        roles(&both),
        (
            200,
            j!([
                "admins",
                "plain-role",
                format!("ou=teams,{BASE}"),
                "analysts"
            ])
        )
    );
    let whole = rigged_with(d, |s| {
        s.user_role_attribute = Some("memberOf".to_owned());
        s.role_base = None;
        s.role_name = "dn".to_owned();
    });
    assert_eq!(roles(&whole).1[0], format!("cn=admins,{GROUPS}"));
}
