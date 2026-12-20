//! docs/specs/index-get-settings: `GET /{index}` and the index settings reads.

use super::{NOW, call, ops, record, rig};

use oss_blob::S3Op;

#[test]
fn metadata_selectors_filter_stored_and_default_settings() {
    let r = rig();
    made(&r);
    let before = ops(&r);
    let reply = call(
        &r,
        "GET",
        "/a/_settings/i*.pri*ty,*_shards?flat_settings",
        None,
    );
    assert_eq!(
        reply.text(),
        r#"{"a":{"settings":{"index.number_of_shards":"2","index.priority":"3"}}}"#
    );
    super::mapping_get::assert_one_get(&r, &before);
    let key = oss_node::settings::registry()
        .expect("registry")
        .index_scoped()
        .next()
        .expect("setting")
        .key;
    let reply = call(
        &r,
        "GET",
        &format!("/a/_settings/*{key}?include_defaults&flat_settings"),
        None,
    );
    let body: serde_json::Value = serde_json::from_str(&reply.text()).expect("response");
    assert!(body["a"]["defaults"][key].is_string(), "{}", reply.text());
    assert_eq!(
        body["a"]["defaults"].as_object().expect("defaults").len(),
        1
    );
}

fn uuid_of(r: &super::Rig, name: &str) -> String {
    record(r, name).expect("created").0
}

fn made(r: &super::Rig) {
    let body = r#"{"settings":{"number_of_shards":2,"refresh_interval":"5s","index.priority":3},"mappings":{"properties":{"t":{"type":"keyword"}}}}"#;
    assert_eq!(call(r, "PUT", "/a", Some(body)).status, 200);
}

// docs/specs/index-get-settings AC-1
#[test]
fn a_settings_read_nests_what_the_descriptor_holds_as_core_does() {
    let r = rig();
    made(&r);
    let before = ops(&r);
    let reply = call(&r, "GET", "/a/_settings", None);
    assert_eq!(reply.status, 200, "{}", reply.text());
    let uuid = uuid_of(&r, "a");
    assert_eq!(
        reply.text(),
        format!(
            r#"{{"a":{{"settings":{{"index":{{"creation_date":"{NOW}","number_of_replicas":"0","number_of_shards":"2","priority":"3","provided_name":"a","refresh_interval":"5s","uuid":"{uuid}"}}}}}}}}"#
        )
    );
    let gets = |o: &[(S3Op, u64)]| {
        o.iter()
            .filter(|(op, _)| *op == S3Op::Get)
            .map(|(_, n)| *n)
            .sum::<u64>()
    };
    // uuid_of read the descriptor once more than the GET did.
    assert_eq!(gets(&ops(&r)) - gets(&before), 2);
}

// docs/specs/index-get-settings AC-2
#[test]
fn flat_settings_and_a_named_setting_narrow_the_answer() {
    let r = rig();
    made(&r);
    let flat = call(
        &r,
        "GET",
        "/a/_settings/number_of_*,index.priority?flat_settings=true",
        None,
    );
    assert_eq!(flat.status, 200, "{}", flat.text());
    assert_eq!(
        flat.text(),
        r#"{"a":{"settings":{"index.number_of_replicas":"0","index.number_of_shards":"2","index.priority":"3"}}}"#
    );
    let none = call(&r, "GET", "/a/_settings/nothing_here", None);
    assert_eq!(none.status, 200, "{}", none.text());
    assert_eq!(none.text(), "{}");
}

#[test]
fn named_settings_read_path_alias_selects_the_same_settings() {
    let r = rig();
    made(&r);
    let selection = "number_of_*,index.priority?flat_settings=true";
    let canonical = call(&r, "GET", &format!("/a/_settings/{selection}"), None);
    let before = ops(&r);
    let alias = call(&r, "GET", &format!("/a/_setting/{selection}"), None);
    assert_eq!(alias.status, 200, "{}", alias.text());
    assert_eq!(alias.text(), canonical.text());
    for ((operation, previous), (_, current)) in before.into_iter().zip(ops(&r)) {
        assert_eq!(current - previous, u64::from(operation == S3Op::Get));
    }
}

// docs/specs/index-get-settings AC-3
#[test]
fn an_index_read_answers_aliases_mappings_and_settings() {
    let r = rig();
    made(&r);
    let reply = call(&r, "GET", "/a?flat_settings=true", None);
    assert_eq!(reply.status, 200, "{}", reply.text());
    let text = reply.text();
    assert!(
        text.starts_with(r#"{"a":{"aliases":{},"mappings":{"properties":{"t":{"type":"keyword"}}},"settings":{"index.creation_date""#),
        "{text}"
    );
}

// docs/specs/index-get-settings AC-4
#[test]
fn a_comma_list_answers_each_index_and_an_absent_one_or_a_wildcard_is_refused() {
    let r = rig();
    made(&r);
    assert_eq!(call(&r, "PUT", "/b", None).status, 200);
    let both = call(&r, "GET", "/a,b/_settings/uuid", None);
    assert_eq!(both.status, 200, "{}", both.text());
    assert_eq!(
        both.text(),
        format!(
            r#"{{"a":{{"settings":{{"index":{{"uuid":"{}"}}}}}},"b":{{"settings":{{"index":{{"uuid":"{}"}}}}}}}}"#,
            uuid_of(&r, "a"),
            uuid_of(&r, "b")
        )
    );
    let missing = call(&r, "GET", "/a,nope/_settings", None);
    assert_eq!(missing.status, 404, "{}", missing.text());
    assert!(missing.text().contains("nope"), "{}", missing.text());
    assert_eq!(call(&r, "GET", "/nope", None).status, 404);
    assert_eq!(call(&r, "GET", "/a*/_settings", None).status, 501);
}

// docs/specs/index-get-settings AC-5
#[test]
fn include_defaults_lists_the_registered_index_settings_not_set() {
    let r = rig();
    made(&r);
    let registry = oss_node::settings::registry().expect("registry");
    let Some(setting) = registry.index_scoped().next() else {
        return;
    };
    let reply = call(
        &r,
        "GET",
        "/a/_settings?flat_settings=true&include_defaults=true",
        None,
    );
    assert_eq!(reply.status, 200, "{}", reply.text());
    let text = reply.text();
    assert!(text.contains(r#","defaults":{"#), "{text}");
    assert!(text.contains(&format!(r#""{}":"#, setting.key)), "{text}");
}
