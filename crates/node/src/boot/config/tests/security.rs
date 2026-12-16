//! The security settings' configuration tests.

use super::*;

// docs/specs/security-config AC-7
#[test]
fn security_is_off_by_default_and_set_by_its_variable() {
    assert!(!NodeConfig::from_lookup(lookup(FS)).expect("valid").security);
    let on = NodeConfig::from_lookup(lookup(&with(&[("OSS_SECURITY", "true")])));
    assert!(on.expect("valid").security);
    assert!(NodeConfig::from_lookup(lookup(&with(&[("OSS_SECURITY", "yes")]))).is_err());
}

// docs/specs/security-authn AC-12: no flag is needed to turn security on
#[test]
fn configuring_an_administrator_turns_security_on_and_the_variable_still_wins() {
    let admin = [
        ("OSS_SECURITY_ADMIN_USER", "root"),
        ("OSS_SECURITY_ADMIN_HASH", "$2b$12$h"),
    ];
    assert!(
        NodeConfig::from_lookup(lookup(&with(&admin)))
            .expect("valid")
            .security
    );
    let off = [admin[0], admin[1], ("OSS_SECURITY", "false")];
    assert!(
        !NodeConfig::from_lookup(lookup(&with(&off)))
            .expect("valid")
            .security
    );
    // On with no administrator is still refused at assembly, never open.
    let on = [("OSS_SECURITY", "true")];
    assert!(
        NodeConfig::from_lookup(lookup(&with(&on)))
            .expect("valid")
            .security
    );
}

// docs/specs/security-authn AC-9
#[test]
fn the_administrator_is_a_pair_and_the_refresh_is_bounded() {
    let c = NodeConfig::from_lookup(lookup(&with(&[
        ("OSS_SECURITY_ADMIN_USER", "root"),
        ("OSS_SECURITY_ADMIN_HASH", "$2b$12$h"),
    ])))
    .expect("valid");
    assert_eq!(
        c.security_admin,
        Some(("root".to_owned(), "$2b$12$h".to_owned()))
    );
    assert_eq!(c.security_refresh_millis, 10_000);
    assert!(
        NodeConfig::from_lookup(lookup(&with(&[("OSS_SECURITY_ADMIN_USER", "root")]))).is_err()
    );
    assert!(NodeConfig::from_lookup(lookup(&with(&[("OSS_SECURITY_REFRESH_MS", "999")]))).is_err());
    assert_eq!(
        NodeConfig::from_lookup(lookup(FS))
            .expect("valid")
            .security_admin,
        None
    );
}

// docs/specs/ltr: the learning to rank store is a switch, on since it was measured
#[test]
fn learning_to_rank_is_on_by_default_and_set_by_its_variable() {
    assert!(NodeConfig::from_lookup(lookup(FS)).expect("valid").ltr);
    let off = NodeConfig::from_lookup(lookup(&with(&[("OSS_LTR", "false")])));
    assert!(!off.expect("valid").ltr);
    assert!(NodeConfig::from_lookup(lookup(&with(&[("OSS_LTR", "maybe")]))).is_err());
}

// docs/specs/ism: no plugin needs a flag to be on; the variable only turns it off
#[test]
fn index_state_management_is_on_by_default_and_set_by_its_variable() {
    assert!(
        NodeConfig::from_lookup(lookup(FS))
            .expect("valid")
            .plugins
            .ism
    );
    let off = NodeConfig::from_lookup(lookup(&with(&[("OSS_ISM", "false")])));
    assert!(!off.expect("valid").plugins.ism);
}

// docs/specs/ism: the runner leaves history documents only when asked
#[test]
fn the_ism_history_is_off_by_default_and_set_by_its_variable() {
    assert!(
        !NodeConfig::from_lookup(lookup(FS))
            .expect("valid")
            .plugins
            .ism_history
    );
    let on = NodeConfig::from_lookup(lookup(&with(&[("OSS_ISM_HISTORY", "true")])));
    assert!(on.expect("valid").plugins.ism_history);
}

// docs/specs/observability: the object routes are on by default and set by their variable
#[test]
fn observability_is_on_by_default_and_set_by_its_variable() {
    let on = NodeConfig::from_lookup(lookup(FS)).expect("valid");
    assert!(on.plugins.observability);
    let off = NodeConfig::from_lookup(lookup(&with(&[("OSS_OBSERVABILITY", "false")])));
    assert!(!off.expect("valid").plugins.observability);
    assert!(NodeConfig::from_lookup(lookup(&with(&[("OSS_OBSERVABILITY", "maybe")]))).is_err());
}

// docs/specs/reports: the definition routes are on by default and set by their variable
#[test]
fn reports_are_on_by_default_and_set_by_their_variable() {
    let on = NodeConfig::from_lookup(lookup(FS)).expect("valid");
    assert!(on.plugins.reports);
    let off = NodeConfig::from_lookup(lookup(&with(&[("OSS_REPORTS", "false")])));
    assert!(!off.expect("valid").plugins.reports);
    assert!(NodeConfig::from_lookup(lookup(&with(&[("OSS_REPORTS", "maybe")]))).is_err());
}

// docs/specs/plugin-system: gRPC plugins load by default and the variable only turns them off
#[test]
fn grpc_plugins_are_on_by_default_and_set_by_their_variable() {
    let on = NodeConfig::from_lookup(lookup(FS)).expect("valid");
    assert!(on.plugins.grpc);
    let off = NodeConfig::from_lookup(lookup(&with(&[("OSS_PLUGINS_GRPC", "false")])));
    assert!(!off.expect("valid").plugins.grpc);
    assert!(NodeConfig::from_lookup(lookup(&with(&[("OSS_PLUGINS_GRPC", "maybe")]))).is_err());
}

// docs/specs/plugin-system AC-32: native libraries load by default and the variable only turns them off
#[test]
fn native_plugins_are_on_by_default_and_set_by_their_variable() {
    assert!(
        NodeConfig::from_lookup(lookup(FS))
            .expect("valid")
            .plugins
            .native
    );
    let off = NodeConfig::from_lookup(lookup(&with(&[("OSS_PLUGINS_NATIVE", "false")])));
    assert!(!off.expect("valid").plugins.native);
    assert!(NodeConfig::from_lookup(lookup(&with(&[("OSS_PLUGINS_NATIVE", "maybe")]))).is_err());
}

// docs/specs/plugin-system AC-29: a stuck native call quarantines up to four by default; both variables are read and bounded
#[test]
fn native_stuck_action_is_quarantine_up_to_four_unless_set() {
    use crate::plugins::{NativeStuck, StuckAction};
    let d = NodeConfig::from_lookup(lookup(FS)).expect("valid");
    assert_eq!(d.plugins.native_stuck, NativeStuck::default());
    let set = NodeConfig::from_lookup(lookup(&with(&[
        ("OSS_PLUGINS_NATIVE_STUCK_ACTION", "exit"),
        ("OSS_PLUGINS_NATIVE_MAX_STUCK", "9"),
    ])))
    .expect("valid");
    assert_eq!(
        set.plugins.native_stuck,
        NativeStuck {
            action: StuckAction::Exit,
            max_stuck: 9
        }
    );
    let q = NodeConfig::from_lookup(lookup(&with(&[(
        "OSS_PLUGINS_NATIVE_STUCK_ACTION",
        "quarantine",
    )])))
    .expect("valid");
    assert_eq!(q.plugins.native_stuck.action, StuckAction::Quarantine);
    for (key, bad) in [
        ("OSS_PLUGINS_NATIVE_STUCK_ACTION", "kill"),
        ("OSS_PLUGINS_NATIVE_MAX_STUCK", "0"),
        ("OSS_PLUGINS_NATIVE_MAX_STUCK", "1025"),
    ] {
        let e = NodeConfig::from_lookup(lookup(&with(&[(key, bad)]))).unwrap_err();
        assert!(e.contains(key), "{e}");
    }
}

// docs/specs/anomaly-detection: no plugin needs a flag to be on; the variable only turns it off
#[test]
fn anomaly_detection_is_on_by_default_and_set_by_its_variable() {
    let on = NodeConfig::from_lookup(lookup(FS)).expect("valid");
    assert!(on.plugins.ad);
    let off = NodeConfig::from_lookup(lookup(&with(&[("OSS_AD", "false")])));
    assert!(!off.expect("valid").plugins.ad);
    assert!(NodeConfig::from_lookup(lookup(&with(&[("OSS_AD", "maybe")]))).is_err());
}

// docs/specs/security-complete AC-21: the JSON Web Token domain is set by its variables
#[test]
fn a_jwt_key_sets_the_domain_and_a_bad_one_is_refused() {
    use crate::security_jwt::Key;
    let secret = "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";
    let none = NodeConfig::from_lookup(lookup(FS)).expect("valid");
    assert!(none.security_jwt.is_none());
    let set = [
        ("OSS_SECURITY_JWT_KEY", secret),
        ("OSS_SECURITY_JWT_ROLES_KEY", "roles"),
        ("OSS_SECURITY_JWT_ISSUER", "me"),
        ("OSS_SECURITY_JWT_SKEW_SECONDS", "5"),
        ("OSS_SECURITY_JWT_MAX_LIFETIME_SECONDS", "600"),
    ];
    let jwt = NodeConfig::from_lookup(lookup(&with(&set)))
        .expect("valid")
        .security_jwt
        .expect("a domain");
    assert!(
        matches!(jwt.keys, crate::security_setting::Keys::Fixed(Key::Secret(ref k)) if k.len() == 32)
    );
    assert_eq!(jwt.rules.subject_key, "sub");
    assert_eq!(jwt.rules.roles_key.as_deref(), Some("roles"));
    assert_eq!(jwt.rules.issuer.as_deref(), Some("me"));
    assert_eq!((jwt.rules.skew, jwt.rules.max_lifetime), (5, Some(600)));
    for bad in [
        [("OSS_SECURITY_JWT_KEY", "c2hvcnQ=")],
        [("OSS_SECURITY_JWT_KEY", "!!!")],
        [("OSS_SECURITY_JWT_PUBLIC_KEY", "not a pem")],
    ] {
        assert!(
            NodeConfig::from_lookup(lookup(&with(&bad))).is_err(),
            "{bad:?}"
        );
    }
    let both = [
        ("OSS_SECURITY_JWT_KEY", secret),
        ("OSS_SECURITY_JWT_PUBLIC_KEY", "x"),
    ];
    assert!(NodeConfig::from_lookup(lookup(&with(&both))).is_err());
    let number = [
        ("OSS_SECURITY_JWT_KEY", secret),
        ("OSS_SECURITY_JWT_SKEW_SECONDS", "soon"),
    ];
    assert!(NodeConfig::from_lookup(lookup(&with(&number))).is_err());
}

// docs/specs/security-complete AC-31: the provider's address turns the domain on.
#[test]
fn an_oidc_address_configures_the_domain_and_excludes_a_static_key() {
    use crate::security_setting::Keys;
    let set = [
        (
            "OSS_SECURITY_OIDC_URL",
            "https://idp.example/.well-known/openid-configuration",
        ),
        ("OSS_SECURITY_OIDC_AUDIENCE", "client-a"),
        ("OSS_SECURITY_OIDC_ROLES_KEY", "groups"),
        ("OSS_SECURITY_OIDC_SKEW_SECONDS", "5"),
        ("OSS_SECURITY_OIDC_REFRESH_SECONDS", "5"),
    ];
    let jwt = NodeConfig::from_lookup(lookup(&with(&set)))
        .expect("valid")
        .security_jwt
        .expect("a domain");
    let Keys::Discovered(d) = jwt.keys else {
        panic!("keys come from the provider");
    };
    assert_eq!(
        d.url,
        "https://idp.example/.well-known/openid-configuration"
    );
    assert_eq!(
        (d.jwks_uri, d.refresh_secs),
        (None, 30),
        "the refresh is at least 30 s"
    );
    assert_eq!(jwt.rules.audience.as_deref(), Some("client-a"));
    assert_eq!(jwt.rules.roles_key.as_deref(), Some("groups"));
    assert_eq!((jwt.rules.subject_key.as_str(), jwt.rules.skew), ("sub", 5));
    assert_eq!(jwt.rules.issuer, None, "the issuer is the provider's");

    let url = ("OSS_SECURITY_OIDC_URL", "https://idp.example/d");
    // An audience is required, or any must be asked for by name.
    assert!(NodeConfig::from_lookup(lookup(&with(&[url]))).is_err());
    let any = NodeConfig::from_lookup(lookup(&with(&[
        url,
        ("OSS_SECURITY_OIDC_AUDIENCE_ANY", "true"),
    ])))
    .expect("any audience, said so")
    .security_jwt
    .expect("a domain");
    assert_eq!(any.rules.audience, None);
    let not_true = [url, ("OSS_SECURITY_OIDC_AUDIENCE_ANY", "yes")];
    assert!(NodeConfig::from_lookup(lookup(&with(&not_true))).is_err());
    let secret = "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";
    for bad in [
        vec![
            url,
            ("OSS_SECURITY_OIDC_AUDIENCE", "a"),
            ("OSS_SECURITY_JWT_KEY", secret),
        ],
        vec![("OSS_SECURITY_OIDC_URL", "http://idp.example/d")],
        vec![
            url,
            ("OSS_SECURITY_OIDC_JWKS_URI", "http://idp.example/keys"),
        ],
        vec![
            url,
            ("OSS_SECURITY_OIDC_AUDIENCE", "a"),
            ("OSS_SECURITY_OIDC_REFRESH_SECONDS", "often"),
        ],
    ] {
        assert!(
            NodeConfig::from_lookup(lookup(&with(&bad))).is_err(),
            "{bad:?}"
        );
    }
    let local = [
        ("OSS_SECURITY_OIDC_URL", "http://127.0.0.1:9/d"),
        ("OSS_SECURITY_OIDC_JWKS_URI", "https://idp.example/keys"),
        ("OSS_SECURITY_OIDC_AUDIENCE", "a"),
    ];
    assert!(NodeConfig::from_lookup(lookup(&with(&local))).is_ok());
}

// docs/specs/security-complete AC-37: the directory's address turns the domain on.
#[test]
fn an_ldap_address_configures_the_domain_and_plain_ldap_is_loopback_only() {
    let base = ("OSS_SECURITY_LDAP_USER_BASE", "ou=people,dc=example,dc=org");
    let off = NodeConfig::from_lookup(lookup(FS)).expect("valid");
    assert!(off.security_ldap.is_none());
    let set = [
        ("OSS_SECURITY_LDAP_URL", "ldaps://dir.example.org"),
        base,
        ("OSS_SECURITY_LDAP_BIND_DN", "cn=svc,dc=example,dc=org"),
        ("OSS_SECURITY_LDAP_BIND_PASSWORD", "pw"),
        ("OSS_SECURITY_LDAP_ROLE_BASE", "ou=groups,dc=example,dc=org"),
    ];
    let ldap = NodeConfig::from_lookup(lookup(&with(&set)))
        .expect("valid")
        .security_ldap
        .expect("a domain");
    assert_eq!((ldap.addresses[0].tls, ldap.addresses[0].port), (true, 636));
    assert_eq!(ldap.user_search, "(uid={0})");
    assert_eq!(ldap.role_search, "(member={0})");
    assert_eq!(
        (ldap.username_attribute.as_str(), ldap.role_name.as_str()),
        ("uid", "cn")
    );
    assert_eq!(ldap.bind_password, "pw");
    for bad in [
        vec![("OSS_SECURITY_LDAP_URL", "ldap://dir.example.org"), base],
        vec![("OSS_SECURITY_LDAP_URL", "ldaps://dir.example.org")],
        vec![
            ("OSS_SECURITY_LDAP_URL", "ldaps://d"),
            base,
            ("OSS_SECURITY_LDAP_BIND_PASSWORD", "pw"),
        ],
        vec![
            ("OSS_SECURITY_LDAP_URL", "ldaps://d"),
            base,
            ("OSS_SECURITY_LDAP_USER_SEARCH", "(uid=x)"),
        ],
        vec![
            ("OSS_SECURITY_LDAP_URL", "ldaps://d"),
            base,
            ("OSS_SECURITY_LDAP_ROLE_SEARCH", "(member={0}"),
        ],
    ] {
        let config = NodeConfig::from_lookup(lookup(&with(&bad)));
        // A filter that is not one is refused when the domain is assembled, not read.
        let bad_filter = bad.iter().any(|(k, _)| k.ends_with("ROLE_SEARCH"));
        assert!(config.is_err() != bad_filter, "{bad:?}");
    }
    let local = [("OSS_SECURITY_LDAP_URL", "ldap://127.0.0.1:3389"), base];
    assert!(NodeConfig::from_lookup(lookup(&with(&local))).is_ok());
}

// docs/specs/anomaly-detection: the checkpoint interval, skew and lag are set by variables within their ranges
#[test]
fn anomaly_detection_timings_default_and_are_set_within_their_ranges() {
    let d = NodeConfig::from_lookup(lookup(FS))
        .expect("valid")
        .plugins
        .ad_bounds;
    assert_eq!(
        (d.checkpoint_interval_ms, d.max_skew_ms, d.visibility_lag_ms),
        (600_000, 5_000, 2_000)
    );
    let set = NodeConfig::from_lookup(lookup(&with(&[
        ("OSS_AD_CHECKPOINT_INTERVAL_MS", "60000"),
        ("OSS_AD_MAX_SKEW_MS", "0"),
        ("OSS_AD_VISIBILITY_LAG_MS", "60000"),
    ])))
    .expect("valid")
    .plugins
    .ad_bounds;
    assert_eq!(
        (
            set.checkpoint_interval_ms,
            set.max_skew_ms,
            set.visibility_lag_ms
        ),
        (60_000, 0, 60_000)
    );
    for (key, bad) in [
        ("OSS_AD_CHECKPOINT_INTERVAL_MS", "999"),
        ("OSS_AD_CHECKPOINT_INTERVAL_MS", "86400001"),
        ("OSS_AD_MAX_SKEW_MS", "60001"),
        ("OSS_AD_VISIBILITY_LAG_MS", "60001"),
        ("OSS_AD_MAX_SKEW_MS", "soon"),
    ] {
        assert!(
            NodeConfig::from_lookup(lookup(&with(&[(key, bad)]))).is_err(),
            "{key}={bad}"
        );
    }
}
