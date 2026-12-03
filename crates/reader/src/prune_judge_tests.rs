//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::*;
use crate::dsl::parse_chunks;

const MAPPING: &str = r#"{"properties":{"tag":{"type":"keyword"},
    "year":{"type":"integer"},"n":{"type":"long"},"at":{"type":"date"},
    "price":{"type":"double"},"ratio":{"type":"float"},"title":{"type":"text"}}}"#;

fn field(name: &str, ty: DigestType, min: DigestBound, max: DigestBound) -> DigestField {
    DigestField {
        name: name.to_owned(),
        ty,
        min,
        max,
        format: None,
        locale: None,
    }
}

/// 2000-01-01 and 2001-01-01, in millis.
const FROM: i64 = 946_684_800_000;
const TO: i64 = 978_307_200_000;
const DAY: i64 = 86_400_000;

/// Year 2000 to 2010, n -5 to 5, at FROM to TO, price -1.5 to
/// 2.5, ratio 0.0 to 0.5.
fn digest() -> PruningDigest {
    let f = |v: f64| DigestBound::float(v).expect("finite");
    PruningDigest::new(vec![
        field(
            "year",
            DigestType::Integer,
            DigestBound::Int(2000),
            DigestBound::Int(2010),
        ),
        field(
            "n",
            DigestType::Long,
            DigestBound::Int(-5),
            DigestBound::Int(5),
        ),
        field(
            "at",
            DigestType::Date,
            DigestBound::Int(FROM),
            DigestBound::Int(TO),
        ),
        field("price", DigestType::Double, f(-1.5), f(2.5)),
        field("ratio", DigestType::Float, f(0.0), f(0.5)),
    ])
}

fn judged_at(body: &str, now: Option<i64>) -> bool {
    let mapping = Mapping::from_json(MAPPING).expect("mapping");
    let analyzer = Analyzer::standard(None);
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    excludes(source.query.as_ref(), &mapping, &analyzer, now, &digest())
}

fn judged(body: &str) -> bool {
    judged_at(body, None)
}

fn range(field: &str, bounds: &str) -> String {
    format!(r#"{{"query":{{"range":{{"{field}":{bounds}}}}}}}"#)
}

#[test]
fn a_range_wholly_outside_excludes_and_one_touching_a_bound_does_not() {
    assert!(judged(&range("year", r#"{"gt":2010}"#)));
    assert!(!judged(&range("year", r#"{"gte":2010}"#)));
    assert!(judged(&range("year", r#"{"lt":2000}"#)));
    assert!(!judged(&range("year", r#"{"lte":2000}"#)));
    assert!(!judged(&range("year", r#"{"gte":1990,"lte":2020}"#)));
    assert!(judged(&range("n", r#"{"gte":6}"#)));
    assert!(!judged(&range("n", r#"{"gte":5}"#)));
    assert!(judged(&range("n", r#"{"lt":-5}"#)));
    assert!(!judged(&range("n", r#"{"lte":-5}"#)));
}

#[test]
fn a_term_on_a_point_field_is_its_one_point_range() {
    assert!(judged(r#"{"query":{"term":{"year":1999}}}"#));
    assert!(!judged(r#"{"query":{"term":{"year":2005}}}"#));
}

#[test]
fn floating_bounds_compare_as_the_points_sort() {
    assert!(judged(&range("price", r#"{"gt":2.5}"#)));
    assert!(!judged(&range("price", r#"{"gte":2.5}"#)));
    assert!(judged(&range("price", r#"{"lt":-1.5}"#)));
    assert!(!judged(&range("price", r#"{"lte":-1.5}"#)));
    assert!(judged(&range("ratio", r#"{"gt":0.5}"#)));
    assert!(!judged(&range("ratio", r#"{"gte":0.5}"#)));
    // -0.0 sorts below the digest's +0.0 minimum.
    assert!(judged(&range("ratio", r#"{"lte":-0.0}"#)));
    assert!(!judged(&range("ratio", r#"{"lte":0.0}"#)));
}

#[test]
fn dates_are_judged_in_millis_and_date_math_at_the_shards_instant() {
    assert!(judged(&range("at", r#"{"gt":"2001-01-01T00:00:00Z"}"#)));
    assert!(!judged(&range("at", r#"{"gte":"2001-01-01T00:00:00Z"}"#)));
    assert!(judged(&range("at", r#"{"lt":"2000-01-01T00:00:00Z"}"#)));
    let now_window = range("at", r#"{"gte":"now-1d"}"#);
    assert!(!judged_at(&now_window, Some(TO + DAY / 2)), "inside");
    assert!(judged_at(&now_window, Some(TO + 2 * DAY)), "outside");
    assert!(
        !judged_at(&now_window, None),
        "refused without an instant: searched"
    );
}

#[test]
fn only_what_must_match_is_followed() {
    let out = r#"{"range":{"year":{"gt":2010}}}"#;
    let inside = r#"{"term":{"tag":"a"}}"#;
    let body =
        |occur: &str| format!(r#"{{"query":{{"bool":{{"{occur}":[{out}],"must":[{inside}]}}}}}}"#);
    assert!(judged(&body("filter")));
    assert!(judged(&format!(
        r#"{{"query":{{"bool":{{"must":[{inside},{out}]}}}}}}"#
    )));
    assert!(!judged(&format!(
        r#"{{"query":{{"bool":{{"should":[{out}],"must":[{inside}]}}}}}}"#
    )));
    assert!(!judged(&body("must_not")));
    assert!(judged(&format!(
        r#"{{"query":{{"constant_score":{{"filter":{out}}}}}}}"#
    )));
    assert!(judged(&format!(
        r#"{{"query":{{"bool":{{"filter":[{{"bool":{{"must":[{out}]}}}}]}}}}}}"#
    )));
    assert!(judged(r#"{"query":{"match_none":{}}}"#));
}

#[test]
fn what_the_digest_does_not_name_or_cannot_judge_is_searched() {
    assert!(!judged(r#"{"size":3}"#), "no query");
    assert!(!judged(r#"{"query":{"match_all":{}}}"#));
    assert!(!judged(r#"{"query":{"term":{"tag":"zzz"}}}"#));
    assert!(!judged(r#"{"query":{"match":{"title":"word"}}}"#));
    // A digest whose type is not the field's width judges nothing.
    let mapping = Mapping::from_json(MAPPING).expect("mapping");
    let analyzer = Analyzer::standard(None);
    let source = parse_chunks([range("year", r#"{"gt":2010}"#).as_bytes()]).expect("parses");
    let long = PruningDigest::new(vec![field(
        "year",
        DigestType::Long,
        DigestBound::Int(2000),
        DigestBound::Int(2010),
    )]);
    assert!(!excludes(
        source.query.as_ref(),
        &mapping,
        &analyzer,
        None,
        &long
    ));
    let floating = PruningDigest::new(vec![field(
        "n",
        DigestType::Long,
        DigestBound::float(0.0).expect("finite"),
        DigestBound::float(1.0).expect("finite"),
    )]);
    let source = parse_chunks([range("n", r#"{"gt":10}"#).as_bytes()]).expect("parses");
    assert!(!excludes(
        source.query.as_ref(),
        &mapping,
        &analyzer,
        None,
        &floating
    ));
}

#[test]
fn a_search_whose_answer_needs_unmatched_documents_is_not_judged() {
    let judgeable =
        |body: &str| super::judgeable(&parse_chunks([body.as_bytes()]).expect("parses"));
    assert!(judgeable(
        r#"{"query":{"match_all":{}},"aggs":{"y":{"max":{"field":"year"}}}}"#
    ));
    assert!(judgeable(
        r#"{"aggs":{"t":{"terms":{"field":"tag"},"aggs":{"m":{"max":{"field":"n"}}}}}}"#
    ));
    assert!(!judgeable(r#"{"aggs":{"g":{"global":{}}}}"#));
    assert!(!judgeable(
        r#"{"aggs":{"t":{"terms":{"field":"tag","min_doc_count":0}}}}"#
    ));
    assert!(!judgeable(
        r#"{"aggs":{"t":{"terms":{"field":"tag"},"aggs":{"g":{"terms":{"field":"tag","min_doc_count":0}}}}}}"#
    ));
    assert!(!judgeable(
        r#"{"aggs":{"s":{"significant_terms":{"field":"tag"}}}}"#
    ));
    assert!(!judgeable(
        r#"{"query":{"match_all":{}},"rescore":{"query":{"rescore_query":{"match_all":{}}}}}"#
    ));
    // Each shard's terms count towards a suggestion, matched or not.
    assert!(!judgeable(
        r#"{"query":{"match_all":{}},"suggest":{"s":{"text":"x","term":{"field":"tag"}}}}"#
    ));
}
