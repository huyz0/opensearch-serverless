use oss_doc::mapping::Formats;
use oss_doc::mapping::json::{Json, parse};

use super::{Kind, Subset};

fn q(text: &str) -> Result<Subset, String> {
    Subset::parse(&parse(text.as_bytes()).expect("json"))
}

fn doc(text: &str) -> Json {
    parse(text.as_bytes()).expect("json")
}

fn kinds(field: &str) -> Option<Kind> {
    match field {
        "tenant" | "tags" | "meta.owner" => Some(Kind::Keyword),
        "n" => Some(Kind::Integral),
        "x" => Some(Kind::Floating),
        "at" => Some(Kind::Date(
            Formats::parse("strict_date_optional_time||epoch_millis").expect("formats"),
        )),
        "on" => Some(Kind::Boolean),
        _ => None,
    }
}

fn hit(query: &str, source: &str) -> bool {
    q(query).expect("query").matches(&doc(source), &kinds)
}

#[test]
fn term_matches_exact_keyword_only() {
    assert!(hit(r#"{"term":{"tenant":"a"}}"#, r#"{"tenant":"a"}"#));
    assert!(hit(
        r#"{"term":{"tenant":{"value":"a"}}}"#,
        r#"{"tenant":"a"}"#
    ));
    assert!(!hit(r#"{"term":{"tenant":"a"}}"#, r#"{"tenant":"A"}"#));
    assert!(!hit(r#"{"term":{"tenant":"a"}}"#, r#"{"other":"a"}"#));
}

#[test]
fn any_value_of_an_array_or_nested_object_matches() {
    assert!(hit(r#"{"term":{"tags":"b"}}"#, r#"{"tags":["a","b"]}"#));
    assert!(hit(
        r#"{"term":{"meta.owner":"z"}}"#,
        r#"{"meta":{"owner":"z"}}"#
    ));
    assert!(hit(
        r#"{"term":{"meta.owner":"z"}}"#,
        r#"{"meta.owner":"z"}"#
    ));
    assert!(hit(
        r#"{"term":{"meta.owner":"z"}}"#,
        r#"{"meta":[{"owner":"y"},{"owner":"z"}]}"#
    ));
}

#[test]
fn integral_fields_truncate_as_the_index_coerces() {
    assert!(hit(r#"{"term":{"n":1}}"#, r#"{"n":1.9}"#));
    assert!(hit(r#"{"term":{"n":7}}"#, r#"{"n":"7"}"#));
    assert!(hit(r#"{"range":{"x":{"gt":1.5,"lte":2}}}"#, r#"{"x":2}"#));
    assert!(!hit(r#"{"range":{"x":{"gt":1.5,"lt":2}}}"#, r#"{"x":2}"#));
}

#[test]
fn dates_compare_in_the_fields_formats() {
    let q = r#"{"range":{"at":{"gte":"2026-01-01","lt":"2026-02-01"}}}"#;
    assert!(hit(q, r#"{"at":"2026-01-15T10:00:00Z"}"#));
    assert!(!hit(q, r#"{"at":"2026-02-01"}"#));
    assert!(hit(q, r#"{"at":1768471200000}"#));
}

#[test]
fn booleans_and_exists() {
    assert!(hit(r#"{"term":{"on":true}}"#, r#"{"on":"true"}"#));
    assert!(!hit(r#"{"term":{"on":true}}"#, r#"{"on":false}"#));
    assert!(hit(r#"{"exists":{"field":"tenant"}}"#, r#"{"tenant":"a"}"#));
    assert!(!hit(
        r#"{"exists":{"field":"tenant"}}"#,
        r#"{"tenant":null}"#
    ));
    assert!(!hit(r#"{"exists":{"field":"tenant"}}"#, r#"{"tenant":[]}"#));
}

#[test]
fn bool_follows_the_index_rules_for_should() {
    let alone = r#"{"bool":{"should":[{"term":{"tenant":"a"}},{"term":{"tenant":"b"}}]}}"#;
    assert!(hit(alone, r#"{"tenant":"b"}"#));
    assert!(!hit(alone, r#"{"tenant":"c"}"#));
    let with_filter =
        r#"{"bool":{"filter":{"term":{"on":true}},"should":{"term":{"tenant":"x"}}}}"#;
    assert!(hit(with_filter, r#"{"on":true,"tenant":"y"}"#));
    let not = r#"{"bool":{"must":{"terms":{"tenant":["a","b"]}},"must_not":{"term":{"n":3}}}}"#;
    assert!(hit(not, r#"{"tenant":"a","n":4}"#));
    assert!(!hit(not, r#"{"tenant":"a","n":3}"#));
    let min = r#"{"bool":{"should":[{"term":{"tenant":"a"}},{"term":{"n":1}}],"minimum_should_match":2}}"#;
    assert!(!hit(min, r#"{"tenant":"a","n":2}"#));
    assert!(hit(min, r#"{"tenant":"a","n":1}"#));
    // With only must_not besides, one should clause must still match.
    let negated = r#"{"bool":{"must_not":{"term":{"n":3}},"should":{"term":{"tenant":"a"}}}}"#;
    assert!(hit(negated, r#"{"tenant":"a","n":4}"#));
    assert!(!hit(negated, r#"{"tenant":"b","n":4}"#));
}

#[test]
fn an_unknown_field_matches_nothing() {
    assert!(!hit(r#"{"term":{"nope":"a"}}"#, r#"{"nope":"a"}"#));
}

#[test]
fn shapes_outside_the_restricted_set_are_refused() {
    for refused in [
        r#"{"match":{"tenant":"a"}}"#,
        r#"{"range":{"at":{"gte":"now-1d"}}}"#,
        r#"{"term":{"tenant":{"value":"a","boost":2}}}"#,
        r#"{"range":{"n":{"gte":1,"format":"x"}}}"#,
        r#"{"term":{"tenant":["a"]}}"#,
        r#"{"bool":{"must":{"wildcard":{"tenant":"a*"}}}}"#,
        r#"{"bool":{"adjust_pure_negative":true}}"#,
        r#"{"term":{"a":"1"},"terms":{"b":["2"]}}"#,
    ] {
        assert!(q(refused).is_err(), "{refused} was accepted");
    }
}

#[test]
fn clause_count_is_bounded() {
    let mut text = String::from(r#"{"bool":{"should":["#);
    for i in 0..super::MAX_CLAUSES {
        if i > 0 {
            text.push(',');
        }
        text.push_str(r#"{"term":{"tenant":"a"}}"#);
    }
    text.push_str("]}}");
    assert!(q(&text).is_err());
}

#[test]
fn fields_lists_every_named_field() {
    let s = q(r#"{"bool":{"must":[{"term":{"tenant":"a"}},{"range":{"n":{"gt":1}}}],"must_not":{"exists":{"field":"on"}}}}"#)
        .expect("query");
    let mut out = Vec::new();
    s.fields(&mut out);
    assert_eq!(out, ["tenant", "n", "on"]);
}

#[test]
fn integral_values_compare_exactly_past_float_precision() {
    let q = r#"{"term":{"n":9007199254740993}}"#;
    assert!(hit(q, r#"{"n":9007199254740993}"#));
    assert!(!hit(q, r#"{"n":9007199254740992}"#));
}

#[test]
fn only_date_math_is_refused_and_keywords_compare_booleans() {
    assert!(q(r#"{"term":{"tenant":"unknown"}}"#).is_ok());
    assert!(q(r#"{"term":{"tenant":"nowhere"}}"#).is_ok());
    assert!(q(r#"{"term":{"tenant":"a||b"}}"#).is_ok());
    for refused in ["now", "now/d", "now+1h", "2020-01-01||+1d"] {
        let text = format!(r#"{{"range":{{"at":{{"gte":"{refused}"}}}}}}"#);
        assert!(q(&text).is_err(), "{refused}");
    }
    assert!(hit(r#"{"term":{"tenant":true}}"#, r#"{"tenant":true}"#));
    assert!(hit(r#"{"term":{"tenant":"true"}}"#, r#"{"tenant":true}"#));
}

#[test]
fn a_number_in_a_date_field_is_read_through_its_formats() {
    let secs = |field: &str| {
        (field == "s").then(|| Kind::Date(Formats::parse("epoch_second").expect("formats")))
    };
    let q = q(r#"{"range":{"s":{"gte":"1700000000"}}}"#).expect("query");
    // 1,700,000,000 seconds, not milliseconds: the index reads seconds.
    assert!(q.matches(&doc(r#"{"s":1700000001}"#), &secs));
    assert!(!q.matches(&doc(r#"{"s":1699999999}"#), &secs));
}

#[test]
fn an_empty_string_in_a_number_field_does_not_exist() {
    assert!(!hit(r#"{"exists":{"field":"n"}}"#, r#"{"n":""}"#));
    assert!(hit(r#"{"exists":{"field":"n"}}"#, r#"{"n":"0"}"#));
    assert!(hit(r#"{"exists":{"field":"tenant"}}"#, r#"{"tenant":""}"#));
}
