//! The stored audit configuration (docs/specs/security-parity/SPEC.md, slice 9).

use oss_coordinator::security::StoredAudit;
use oss_doc::mapping::json::{Json, parse};

fn config(body: &str) -> StoredAudit {
    StoredAudit::from_body(body.as_bytes()).expect("valid")
}

// docs/specs/security-parity AC-10
#[test]
fn an_empty_body_is_the_plugins_defaults_and_nothing_is_recorded() {
    let audit = config("{}");
    assert!(!audit.enabled());
    assert!(!audit.records("FAILED_LOGIN", None));
    let answer = parse(audit.render().as_bytes()).expect("json");
    let recorded = answer
        .get("config")
        .and_then(|c| c.get("audit"))
        .expect("audit");
    assert_eq!(
        recorded.get("ignore_users"),
        Some(&Json::Arr(vec![Json::Str("kibanaserver".to_owned())]))
    );
}

// docs/specs/security-parity AC-10
#[test]
fn enabling_records_the_categories_not_disabled_and_not_for_ignored_users() {
    let audit = config(
        r#"{"enabled":true,"audit":{"disabled_categories":["AUTHENTICATED"],"disabled_rest_categories":["BAD_HEADERS"],"ignore_users":["svc"]}}"#,
    );
    assert!(audit.records("FAILED_LOGIN", Some("someone")));
    assert!(
        audit.records("GRANTED_PRIVILEGES", None),
        "only the listed are off"
    );
    assert!(!audit.records("AUTHENTICATED", None));
    assert!(!audit.records("BAD_HEADERS", None));
    assert!(!audit.records("FAILED_LOGIN", Some("svc")));
    let off = config(r#"{"enabled":true,"audit":{"enable_rest":false}}"#);
    assert!(!off.records("FAILED_LOGIN", None));
}

// docs/specs/security-parity AC-11
#[test]
fn what_the_plugin_would_refuse_is_refused() {
    for (body, why) in [
        ("nope", "Wrong request body"),
        (r#"{"bogus":1}"#, "Unrecognized field [bogus]"),
        (
            r#"{"audit":{"bogus":1}}"#,
            "Unrecognized field [bogus] of [audit]",
        ),
        (
            r#"{"audit":{"disabled_categories":["NOT_ONE"]}}"#,
            "not a valid audit setting",
        ),
        (
            r#"{"audit":{"ignore_users":"svc"}}"#,
            "not a valid audit setting",
        ),
        (r#"{"enabled":"yes"}"#, "not a valid audit setting"),
        (
            r#"{"compliance":{"read_watched_fields":[]}}"#,
            "not a valid audit setting",
        ),
    ] {
        let refused = StoredAudit::from_body(body.as_bytes()).expect_err(body);
        assert_eq!(refused.status, 400, "{body}");
        assert!(refused.body.contains(why), "{body}: {}", refused.body);
    }
}

#[test]
fn the_stored_text_round_trips_with_or_without_the_config_wrapper() {
    let audit = config(r#"{"config":{"enabled":true,"compliance":{"enabled":false}}}"#);
    assert!(audit.enabled());
    let stored = audit.to_stored();
    assert_eq!(StoredAudit::from_stored(stored.as_bytes()), Some(audit));
    assert_eq!(StoredAudit::from_stored(b"{\"bogus\":1}"), None);
}
