//! Tests of the security settings a node follows.

use super::*;
use std::collections::BTreeMap;

fn source(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[test]
fn the_refresh_and_audit_queue_follow_the_register_and_skip_a_bad_value() {
    let rt = SecurityRuntime::new();
    rt.apply(&source(&[
        ("serverless.security.refresh_millis", "2500"),
        ("serverless.security.audit.queue_size", "64"),
    ]));
    assert_eq!(rt.current().refresh_millis, Some(2500));
    assert_eq!(rt.current().audit_queue, Some(64));
    rt.apply(&source(&[
        ("serverless.security.refresh_millis", "10"),
        ("serverless.security.audit.queue_size", "many"),
    ]));
    assert_eq!(rt.current().refresh_millis, None, "below the bound");
    assert_eq!(rt.current().audit_queue, None, "no number");
}

// docs/specs/security-parity AC-8
#[test]
fn nothing_set_changes_nothing() {
    let rt = SecurityRuntime::new();
    rt.apply(&source(&[]));
    assert_eq!(*rt.current(), Held::default());
}

// docs/specs/security-parity AC-8
#[test]
fn the_settings_are_read_from_the_register() {
    let rt = SecurityRuntime::new();
    rt.apply(&source(&[
        (ALLOW_CONFIG_MODIFICATION, "true"),
        (ROLES_ENABLED, "ops, admin"),
        (
            "plugins.security.restapi.endpoints_disabled.ops.ROLES",
            "put,DELETE",
        ),
        (
            "plugins.security.restapi.endpoints_disabled.ops.SECURITYCONFIG",
            "*",
        ),
        (PASSWORD_REGEX, "^[a-z]{8,}$"),
        (PASSWORD_MESSAGE, "lower case, eight or more"),
    ]));
    let held = rt.current();
    assert!(held.allow_config_write);
    assert_eq!(
        held.roles_enabled.as_deref(),
        Some(&["ops".to_owned(), "admin".to_owned()][..])
    );
    let ops = vec!["ops".to_owned()];
    assert!(held.blocks(&ops, "roles", "PUT"));
    assert!(!held.blocks(&ops, "roles", "GET"));
    assert!(
        !held.blocks(&ops, "securityconfig", "PUT"),
        "never disabled"
    );
    assert_eq!(
        held.password_refusal("short"),
        Some("lower case, eight or more".to_owned())
    );
    assert_eq!(held.password_refusal("longenough"), None);
}

// docs/specs/security-parity AC-65
#[test]
fn the_admin_api_switch_is_read_and_off_unless_true() {
    let rt = SecurityRuntime::new();
    assert!(!rt.current().admin_api);
    rt.apply(&source(&[(ADMIN_API_ENABLED, "TRUE")]));
    assert!(rt.current().admin_api);
    rt.apply(&source(&[(ADMIN_API_ENABLED, "yes")]));
    assert!(!rt.current().admin_api);
}

// docs/specs/security-parity AC-67
#[test]
fn reload_is_off_and_keeps_the_names_unless_set_otherwise() {
    let rt = SecurityRuntime::new();
    assert!(!rt.current().cert_reload);
    assert!(rt.current().cert_reload_same_names);
    rt.apply(&source(&[
        (CERT_RELOAD_ENABLED, "true"),
        (CERT_RELOAD_SAME_NAMES, "FALSE"),
    ]));
    assert!(rt.current().cert_reload);
    assert!(!rt.current().cert_reload_same_names);
    rt.apply(&source(&[(CERT_RELOAD_SAME_NAMES, "no")]));
    assert!(!rt.current().cert_reload, "unset again");
    assert!(
        rt.current().cert_reload_same_names,
        "only false turns it off"
    );
}

#[test]
fn a_rule_that_is_not_a_regex_is_not_put_in_force() {
    let rt = SecurityRuntime::new();
    rt.apply(&source(&[(PASSWORD_REGEX, "(unclosed")]));
    assert_eq!(rt.current().password_refusal("x"), None);
    rt.apply(&source(&[(
        PASSWORD_REGEX,
        &"a".repeat(MAX_REGEX_BYTES + 1),
    )]));
    assert_eq!(rt.current().password_regex, None);
}

// docs/specs/security-parity AC-59
#[test]
fn the_saml_settings_reach_the_listener_once_a_change() {
    use std::sync::Mutex;
    let rt = SecurityRuntime::new();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    assert!(rt.on_change(Box::new(move |h| log.lock().unwrap().push(h.saml.clone()))));
    assert!(!rt.on_change(Box::new(|_| {})), "one listener");
    let url = "plugins.security.saml.idp.metadata_url";
    rt.apply(&source(&[(url, "https://idp/md"), (ROLES_ENABLED, "ops")]));
    rt.apply(&source(&[(url, "https://idp/md"), (ROLES_ENABLED, "ops")]));
    rt.apply(&source(&[]));
    let seen = seen.lock().unwrap();
    assert_eq!(
        *seen,
        vec![
            Vec::new(),
            vec![(url.to_owned(), "https://idp/md".to_owned())],
            Vec::new(),
        ],
        "now, then each change, never an unchanged read"
    );
}
