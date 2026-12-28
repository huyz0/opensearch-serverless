//! `ip_range` parsed into its range filters, and written out.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use crate::aggs::bucket::filters::{FilterKind, FiltersResult, FiltersSpec};
use crate::aggs::bucket::filters_render::write_filters;
use crate::dsl::{Query, Value, parse_chunks};

fn parsed(body: &str) -> (String, FiltersSpec) {
    let body = format!(r#"{{"aggs":{{"r":{{"ip_range":{body}}}}}}}"#);
    let agg = parse_chunks([body.as_bytes()])
        .expect("parses")
        .aggs
        .remove(0);
    (agg.field, *agg.filters.expect("filters"))
}

fn failure(body: &str) -> crate::failure::Failure {
    let body = format!(r#"{{"aggs":{{"r":{{"ip_range":{body}}}}}}}"#);
    parse_chunks([body.as_bytes()])
        .expect_err("refused")
        .into_failure()
}

fn bound(v: Option<&Value>) -> Option<&str> {
    v.map(Value::text)
}

#[test]
fn ranges_sort_by_bounds_and_are_keyed_by_them_or_their_block() {
    let (field, spec) = parsed(
        r#"{"field":"ip","ranges":[{"from":"10.0.0.5"},{"to":"::FFFF:10.0.0.5"},{"mask":"10.0.0.0/25"},{"key":"all","mask":"::/0"},{"from":"10.0.0.0","to":"10.0.0.5","key":"low"}]}"#,
    );
    assert_eq!(field, "ip");
    assert!(!spec.keyed);
    let keys: Vec<&str> = spec.filters.iter().map(|(k, _)| k.as_str()).collect();
    // None first by `from`; equal `from`s by `to`, none last.
    assert_eq!(
        keys,
        ["*-10.0.0.5", "all", "low", "10.0.0.0/25", "10.0.0.5-*"]
    );
    let bounds: Vec<(Option<&str>, Option<&str>)> = spec
        .bounds
        .iter()
        .map(|(f, t)| (f.as_deref(), t.as_deref()))
        .collect();
    assert_eq!(
        bounds,
        [
            (None, Some("10.0.0.5")),
            (None, None),
            (Some("10.0.0.0"), Some("10.0.0.5")),
            (Some("10.0.0.0"), Some("10.0.0.128")),
            (Some("10.0.0.5"), None),
        ]
    );
    match &spec.filters[2].1 {
        Query::Range {
            field,
            from,
            to,
            include_lower,
            include_upper,
            ..
        } => {
            assert_eq!(field, "ip");
            assert_eq!(
                (bound(from.as_ref()), bound(to.as_ref())),
                (Some("10.0.0.0"), Some("10.0.0.5"))
            );
            assert!(*include_lower && !*include_upper);
        }
        other => panic!("filter {other:?}"),
    }
    // The last IPv4 block ends past the last mapped address.
    let (_, spec) = parsed(r#"{"field":"ip","keyed":true,"ranges":{"mask":"0.0.0.0/0"}}"#);
    assert!(spec.keyed);
    assert_eq!(
        spec.bounds,
        [(Some("0.0.0.0".to_owned()), Some("::1:0:0:0".to_owned()))]
    );
}

#[test]
fn bad_bodies_are_refused_with_the_javas_messages() {
    let f = failure(r#"{"field":"ip","ranges":[{"from":"nope"}]}"#);
    assert_eq!(f.kind, "x_content_parse_exception");
    assert!(
        f.reason
            .ends_with("[ip_range] failed to parse field [ranges]"),
        "{}",
        f.reason
    );
    let cause = f.cause.as_deref().expect("a cause");
    assert_eq!(cause.reason, "'nope' is not an IP string literal.");
    let f = failure(r#"{"field":"ip","ranges":[{"mask":"10.0.0.0/40"}]}"#);
    assert!(
        f.cause
            .as_deref()
            .is_some_and(|c| c.reason.starts_with("Illegal prefix length [40]")),
        "{f:?}"
    );
    let f = failure(r#"{"field":"ip","ranges":[{"bogus":1}]}"#);
    assert_eq!(
        f.cause.as_deref().map(|c| c.reason.as_str()),
        Some("Unexpected ip range parameter: [bogus]")
    );
    let f = failure(r#"{"field":"ip","ranges":["x"]}"#);
    assert_eq!(
        f.cause.as_deref().map(|c| c.reason.as_str()),
        Some("[ranges] must contain objects, but hit a VALUE_STRING")
    );
    for (body, reason) in [
        (
            r#"{"field":"ip","ranges":[]}"#,
            "No [ranges] specified for the [r] aggregation",
        ),
        (
            r#"{"ranges":[{"to":"1.2.3.4"}]}"#,
            "Required one of fields [field, script], but none were specified. ",
        ),
        (
            r#"{"field":"ip","script":"x","ranges":[]}"#,
            "[ip_range] does not support scripts",
        ),
        (
            r#"{"field":"ip","missing":"1.2.3.4","ranges":[]}"#,
            "the [ip_range] aggregation's [missing] is not supported by this node yet",
        ),
    ] {
        assert_eq!(failure(body).reason, reason, "{body}");
    }
    assert!(
        failure(r#"{"field":"ip","bogus":1}"#)
            .reason
            .ends_with("[ip_range] unknown field [bogus]"),
    );
    assert!(
        failure(r#"{"field":1}"#)
            .reason
            .ends_with("[ip_range] field doesn't support values of type: VALUE_NUMBER"),
    );
}

#[test]
fn a_bucket_writes_its_key_unless_keyed_then_its_bounds() {
    let result = |keyed| FiltersResult {
        kind: FilterKind::IpRange,
        keyed,
        buckets: vec![("*-10.0.0.5".to_owned(), 2), ("10.0.0.5-*".to_owned(), 1)],
        bounds: vec![
            (None, Some("10.0.0.5".to_owned())),
            (Some("10.0.0.5".to_owned()), None),
        ],
        ..FiltersResult::default()
    };
    let written = |keyed| {
        let mut out = Vec::new();
        write_filters(&mut out, &result(keyed)).expect("writes");
        String::from_utf8(out).expect("utf-8")
    };
    assert_eq!(
        written(false),
        r#""buckets":[{"key":"*-10.0.0.5","to":"10.0.0.5","doc_count":2},{"key":"10.0.0.5-*","from":"10.0.0.5","doc_count":1}]"#
    );
    assert_eq!(
        written(true),
        r#""buckets":{"*-10.0.0.5":{"to":"10.0.0.5","doc_count":2},"10.0.0.5-*":{"from":"10.0.0.5","doc_count":1}}"#
    );
}
