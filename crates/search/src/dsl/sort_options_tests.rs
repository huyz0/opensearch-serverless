//! docs/specs/sort-field-options AC-1: a field sort's `missing`, `mode`,
//! `unmapped_type` and `numeric_type`, read as `FieldSortBuilder.PARSER` reads
//! them at OpenSearch 3.10.0. Compiled only under `#[cfg(test)]`.

#![cfg(test)]

use oss_rest::json::{Limits, Tokenizer};

use super::{FieldSortOptions, Missing, NumericType, SortKey, SortMode, parse_sort};
use crate::dsl::error::DslError;
use crate::dsl::tokens::Recorder;

fn sort(doc: &str) -> Result<Vec<SortKey>, DslError> {
    let mut rec = Recorder::new(1 << 16);
    let mut t = Tokenizer::new(Limits::default());
    t.feed(doc.as_bytes(), &mut rec).expect("feeds");
    t.finish(&mut rec).expect("finishes");
    let mut p = rec.parser();
    p.next_token();
    parse_sort(&mut p)
}

fn options(doc: &str) -> FieldSortOptions {
    match sort(doc).expect("parses").remove(0) {
        SortKey::Field { options, .. } => options,
        other => panic!("not a field sort: {other:?}"),
    }
}

/// The reason, and the cause's reason when there is one.
fn refusal(doc: &str) -> (String, Option<String>) {
    let f = sort(doc).expect_err("refused").into_failure();
    (f.reason, f.cause.map(|c| c.reason))
}

#[test]
fn discover_s_sort_names_an_unmapped_type() {
    let keys =
        sort(r#"[{"@timestamp":{"order":"desc","unmapped_type":"boolean"}}]"#).expect("parses");
    assert_eq!(
        keys,
        vec![SortKey::Field {
            field: "@timestamp".into(),
            ascending: false,
            nested: None,
            options: FieldSortOptions {
                unmapped_type: Some("boolean".into()),
                ..FieldSortOptions::default()
            },
        }]
    );
}

#[test]
fn every_option_is_read() {
    let o = options(
        r#"{"n":{"missing":"_first","mode":"AVG","numeric_type":"DOUBLE","unmapped_type":"long"}}"#,
    );
    assert_eq!(
        o,
        FieldSortOptions {
            missing: Some(Missing::First),
            mode: Some(SortMode::Avg),
            unmapped_type: Some("long".into()),
            numeric_type: Some(NumericType::Double),
        }
    );
    assert!(!o.is_default());
    let missing = |v: &str| options(&format!(r#"{{"n":{{"missing":{v}}}}}"#)).missing;
    assert_eq!(missing(r#""_last""#), Some(Missing::Last));
    assert_eq!(missing("-2.5"), Some(Missing::Number("-2.5".into())));
    assert_eq!(missing(r#""abc""#), Some(Missing::Text("abc".into())));
    assert_eq!(missing("true"), Some(Missing::Text("true".into())));
    assert_eq!(missing("null"), Some(Missing::Last));
    assert!(options(r#"{"n":{"missing":"_last"}}"#).is_default());
    for (name, mode) in [
        ("min", SortMode::Min),
        ("max", SortMode::Max),
        ("sum", SortMode::Sum),
        ("median", SortMode::Median),
    ] {
        assert_eq!(
            options(&format!(r#"{{"n":{{"mode":"{name}"}}}}"#)).mode,
            Some(mode)
        );
    }
    for (name, ty) in [
        ("long", NumericType::Long),
        ("date", NumericType::Date),
        ("date_nanos", NumericType::DateNanos),
    ] {
        let o = options(&format!(r#"{{"n":{{"numeric_type":"{name}"}}}}"#));
        assert_eq!(o.numeric_type, Some(ty));
        assert_eq!(ty.name(), name);
    }
    assert!(SortMode::Median.numeric_only() && !SortMode::Max.numeric_only());
}

#[test]
fn bad_values_fail_as_object_parser_fails_them() {
    assert_eq!(
        refusal(r#"{"n":{"mode":"middle"}}"#),
        (
            "[1:14] [field_sort] failed to parse field [mode]".into(),
            Some("Unknown SortMode [middle]".into())
        )
    );
    assert_eq!(
        refusal(r#"{"n":{"numeric_type":"INT"}}"#),
        (
            "[1:22] [field_sort] failed to parse field [numeric_type]".into(),
            Some(
                "invalid value for [numeric_type], must be [long, double, date, date_nanos], got int"
                    .into()
            )
        )
    );
    assert_eq!(
        refusal(r#"{"n":{"mode":1}}"#).0,
        "[1:14] [field_sort] mode doesn't support values of type: VALUE_NUMBER"
    );
    assert_eq!(
        refusal(r#"{"n":{"unmapped_type":["long"]}}"#).0,
        "[1:23] [field_sort] unmapped_type doesn't support values of type: START_ARRAY"
    );
    assert_eq!(
        refusal(r#"{"n":{"missing":{}}}"#).0,
        "[1:17] [field_sort] missing doesn't support values of type: START_OBJECT"
    );
}
