//! The stored audit configuration (docs/specs/security-parity/SPEC.md, slice 9).

use oss_coordinator::security::StoredAudit;
use oss_doc::mapping::json::{Json, parse};

fn config(body: &str) -> StoredAudit {
    StoredAudit::from_body(body.as_bytes()).expect("valid")
}

// docs/specs/security-parity AC-40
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

// docs/specs/security-parity AC-40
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

// docs/specs/security-parity AC-41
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

// docs/specs/security-parity AC-86
#[test]
fn the_compliance_configuration_is_compiled_and_what_it_cannot_honour_is_refused() {
    let audit = config(
        r#"{"enabled":true,"compliance":{"read_watched_fields":{"hr-*":["salary","address.*"],"logs":[]},"write_watched_indices":["orders","pay?"],"read_metadata_only":false}}"#,
    );
    let c = audit.compliance().expect("compliance is on");
    assert!(c.watches_reads("hr-eu"));
    assert!(c.watches_field("hr-eu", "salary"));
    assert!(c.watches_field("hr-eu", "address.city"));
    assert!(!c.watches_field("hr-eu", "name"));
    assert!(!c.watches_reads("other"));
    assert!(
        c.watches_reads("logs"),
        "an entry with no fields still names the index"
    );
    assert!(!c.watches_field("logs", "anything"));
    assert!(c.watches_writes("orders"));
    assert!(c.watches_writes("pay1"));
    assert!(!c.watches_writes("pay12"));
    assert!(!c.read_metadata_only());
    assert!(c.write_metadata_only(), "the default");

    let everything = config(
        r#"{"enabled":true,"compliance":{"read_watched_fields":{"*":["*"]},"write_watched_indices":["*"]}}"#,
    );
    let c = everything.compliance().expect("on");
    assert!(
        !c.watches_reads("security-auditlog-2026.12.08"),
        "the audit index is never watched"
    );
    assert!(!c.watches_field("security-auditlog-2026.12.08", "x"));
    assert!(!c.watches_writes("security-auditlog-2026.12.08"));
    assert!(c.watches_writes("security-other"));

    // Stored diffs with metadata only are stock's harmless pair and load.
    config(r#"{"compliance":{"write_log_diffs":true}}"#);
    for (body, why) in [
        (
            r#"{"compliance":{"write_log_diffs":true,"write_metadata_only":false}}"#,
            "previous document",
        ),
        (
            r#"{"compliance":{"write_watched_indices":["/ord.*/"]}}"#,
            "regular expression",
        ),
        (
            r#"{"compliance":{"read_watched_fields":{"/hr.*/":["a"]}}}"#,
            "regular expression",
        ),
        (
            r#"{"compliance":{"read_ignore_users":["/svc.*/"]}}"#,
            "regular expression",
        ),
        (
            r#"{"compliance":{"read_watched_fields":{"hr":"salary"}}}"#,
            "not a valid audit setting",
        ),
        (
            r#"{"compliance":{"read_watched_fields":{"hr":[1]}}}"#,
            "not a valid audit setting",
        ),
        (
            r#"{"compliance":{"read_watched_fields":{"":["a"]}}}"#,
            "not a valid audit setting",
        ),
    ] {
        let refused = StoredAudit::from_body(body.as_bytes()).expect_err(body);
        assert_eq!(refused.status, 400, "{body}");
        assert!(refused.body.contains(why), "{body}: {}", refused.body);
    }
    let long = format!(
        r#"{{"compliance":{{"read_watched_fields":{{"{}":["a"]}}}}}}"#,
        "x".repeat(257)
    );
    assert_eq!(
        StoredAudit::from_body(long.as_bytes())
            .expect_err("long")
            .status,
        400
    );
    let many: Vec<String> = (0..257).map(|i| format!(r#""i{i}":["a"]"#)).collect();
    let many = format!(
        r#"{{"compliance":{{"read_watched_fields":{{{}}}}}}}"#,
        many.join(",")
    );
    assert_eq!(
        StoredAudit::from_body(many.as_bytes())
            .expect_err("many")
            .status,
        400
    );
}

// docs/specs/security-parity AC-86
#[test]
fn compliance_events_follow_the_switches_and_ignore_lists() {
    use oss_coordinator::security::ComplianceKind as K;
    assert!(
        config("{}").compliance().is_none(),
        "auditing is off by default"
    );
    assert!(
        config(r#"{"enabled":true,"compliance":{"enabled":false}}"#)
            .compliance()
            .is_none()
    );
    let audit = config(
        r#"{"enabled":true,"audit":{"disabled_categories":["COMPLIANCE_DOC_WRITE"]},"compliance":{"read_ignore_users":["svc-*"],"write_ignore_users":["bulk"]}}"#,
    );
    let c = audit.compliance().expect("on");
    assert!(c.raises(K::DocRead, Some("alice")));
    assert!(c.raises(K::DocRead, None));
    assert!(!c.raises(K::DocRead, Some("svc-reporting")));
    assert!(!c.raises(K::DocWrite, Some("alice")), "a disabled category");
    assert!(
        c.raises(K::InternalRead, Some("alice")),
        "internal_config defaults on"
    );
    assert!(!c.raises(K::InternalRead, Some("svc-x")));
    assert!(!c.raises(K::InternalWrite, Some("bulk")));
    assert!(
        c.raises(K::InternalWrite, Some("svc-x")),
        "write ignores are their own list"
    );
    assert!(!c.raises(K::External, None), "external_config defaults off");

    let quiet =
        config(r#"{"enabled":true,"compliance":{"internal_config":false,"external_config":true}}"#);
    let c = quiet.compliance().expect("on");
    assert!(!c.raises(K::InternalRead, Some("alice")));
    assert!(!c.raises(K::InternalWrite, Some("alice")));
    assert!(c.raises(K::External, None));
    assert_eq!(K::External.name(), "COMPLIANCE_EXTERNAL_CONFIG");
}

#[test]
fn glob_takes_stars_and_question_marks() {
    use oss_coordinator::security::glob;
    for (p, t, ok) in [
        ("*", "", true),
        ("a*b", "ab", true),
        ("a*b", "axxb", true),
        ("a*b", "axxc", false),
        ("a?c", "abc", true),
        ("a?c", "ac", false),
        ("a**", "a", true),
        ("abc", "abcd", false),
        ("*x*y", "axbxcy", true),
    ] {
        assert_eq!(glob(p, t), ok, "{p} {t}");
    }
}
