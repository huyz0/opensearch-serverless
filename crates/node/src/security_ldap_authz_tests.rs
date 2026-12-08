//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::*;

// docs/specs/security-parity AC-34
#[test]
fn skipped_names_match_whole_with_star_and_question_mark() {
    for (pattern, name) in [
        ("svc-*", "svc-ingest"),
        ("*", "anyone"),
        ("a?c", "abc"),
        ("*admin*", "the-admin-user"),
        ("a*b*c", "aXXbYYc"),
        ("", ""),
        ("**", ""),
    ] {
        assert!(wildcard(pattern, name), "{pattern} {name}");
    }
    for (pattern, name) in [
        ("svc-*", "my-svc-x"),
        ("a?c", "ac"),
        ("abc", "ABC"),
        ("a*b", "aXbY"),
        ("", "x"),
        ("?", ""),
    ] {
        assert!(!wildcard(pattern, name), "{pattern} {name}");
    }
    // A pattern that would explode under backtracking ends quickly.
    let t = std::time::Instant::now();
    assert!(!wildcard(
        &"*a".repeat(30),
        &"a".repeat(60).replace("aa", "ab")
    ));
    assert!(t.elapsed() < std::time::Duration::from_millis(200));
    assert_eq!(Kind::parse("cert"), Some(Kind::Cert));
    assert_eq!(Kind::parse("ldap"), None);
}

/// Lookups for `kinds` against a directory nobody listens on.
fn unreachable(kinds: Vec<Kind>) -> DirectoryRoles {
    use crate::security_ldap::Address;
    let settings = crate::security_ldap::LdapSettings {
        addresses: vec![Address::parse("ldap://127.0.0.1:1").expect("loopback")],
        bind_dn: Some("cn=svc".to_owned()),
        bind_password: "pw".to_owned(),
        user_base: "dc=x".to_owned(),
        user_search: "(uid={0})".to_owned(),
        username_attribute: "uid".to_owned(),
        role_base: None,
        role_search: "(member={0})".to_owned(),
        role_name: "cn".to_owned(),
        user_role_attribute: None,
        nested_depth: 0,
        authz: None,
        ca: Vec::new(),
    };
    let ldap = Arc::new(Ldap::new(settings).expect("ldap"));
    let blobs: Arc<dyn oss_blob::BlobStore> = Arc::new(oss_blob::Emulator::new(1 << 24, 0));
    let budget = oss_mem::MemoryBudget::new(
        &oss_mem::BudgetConfig::new(64 << 20)
            .with_pool(oss_mem::Pool::RequestBodies, 32 << 20)
            .expect("config"),
    );
    let clock: Clock = Arc::new(|| 1_000_000);
    let state = Arc::new(
        SecurityState::new(
            &blobs,
            "",
            1 << 12,
            10_000,
            ("admin".into(), "x".into()),
            &budget,
            Arc::clone(&clock),
        )
        .expect("state"),
    );
    let authz = AuthzSettings {
        kinds,
        ttl_millis: 60_000,
        skip_users: Vec::new(),
    };
    DirectoryRoles::new(ldap, authz, state, clock)
}

// docs/specs/security-parity AC-39
#[test]
fn listing_cert_covers_whole_dns_and_a_dn_shaped_value_is_never_looked_up() {
    let both = unreachable(vec![Kind::Cert]);
    assert_eq!(
        both.roles(Kind::Cert, "CN=admin,O=Acme").0,
        Outcome::Skipped
    );
    assert_ne!(
        both.roles(Kind::CertDn, "CN=admin,O=Acme").0,
        Outcome::Skipped
    );
    let other = unreachable(vec![Kind::Jwt]);
    assert_eq!(
        other.roles(Kind::CertDn, "CN=admin,O=Acme").0,
        Outcome::Skipped
    );
    assert_eq!(Kind::parse("certdn"), None, "no setting names it");
}
