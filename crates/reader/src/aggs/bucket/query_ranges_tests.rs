//! The range a search's query requires of a field bounds a histogram's
//! buckets (docs/specs/query-range-bound).
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

// ARITH: test sizes are small constants; an overflow panics the test, which
// fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use lucene_analysis::Analyzer;
use oss_testkit::index::Spec;

use crate::aggs::bucket::query_ranges::QueryRanges;
use crate::aggs::bucket::{fixed_subs, keyed_subs};
use crate::aggs::metric::collect::tests::shard_of;
use crate::aggs::metric::write_aggregations;
use crate::dsl::{SearchSource, parse_chunks};
use crate::mapping::FieldType;
use crate::search::search;

const HOUR: i64 = 3_600_000;

fn ranges(s: &SearchSource) -> QueryRanges<'_> {
    QueryRanges::of(s.query.as_ref(), s.now_millis)
}

fn source(body: &str) -> SearchSource {
    parse_chunks([body.as_bytes()]).expect("parses")
}

fn bounds(query: &str, field: &str, ty: &FieldType, now: Option<i64>) -> Option<(i64, i64)> {
    let source = source(&format!(r#"{{"query":{query}}}"#));
    QueryRanges::of(source.query.as_ref(), now).of_field(field, ty)
}

// AC-1
#[test]
fn a_required_range_bounds_the_field() {
    let long = FieldType::Long;
    assert_eq!(
        bounds(r#"{"range":{"n":{"gte":10,"lt":20}}}"#, "n", &long, None),
        Some((10, 19))
    );
    assert_eq!(
        bounds(r#"{"range":{"n":{"gt":10}}}"#, "n", &long, None),
        Some((11, i64::MAX))
    );
    // A `bool`'s `must` and `filter` clauses are all required: their ranges intersect.
    assert_eq!(
        bounds(
            r#"{"bool":{"must":[{"range":{"n":{"gte":10}}}],"filter":[{"range":{"n":{"lte":50}}},{"range":{"n":{"lte":30}}}]}}"#,
            "n",
            &long,
            None
        ),
        Some((10, 30))
    );
    // A `should` or `must_not` clause does not bound the documents that match.
    for query in [
        r#"{"bool":{"should":[{"range":{"n":{"gte":10}}}]}}"#,
        r#"{"bool":{"must_not":[{"range":{"n":{"gte":10}}}]}}"#,
        r#"{"range":{"m":{"gte":10}}}"#,
        r#"{"term":{"n":10}}"#,
        r#"{"match_all":{}}"#,
    ] {
        assert_eq!(bounds(query, "n", &long, None), None, "{query}");
    }
    // A range nothing is in.
    let (min, max) = bounds(r#"{"range":{"n":{"gt":5,"lt":6}}}"#, "n", &long, None).expect("read");
    assert!(min > max, "{min} {max}");
    // A decimal field's doc values are encoded: no bound is read.
    assert_eq!(
        bounds(
            r#"{"range":{"n":{"gte":1}}}"#,
            "n",
            &FieldType::Double,
            None
        ),
        None
    );
    assert_eq!(QueryRanges::NONE.of_field("n", &long), None);
}

// AC-2
#[test]
fn a_date_range_reads_its_date_math_at_the_searchs_instant() {
    let date = FieldType::Date;
    let now = 10 * HOUR;
    assert_eq!(
        bounds(
            r#"{"range":{"day":{"gte":"now-1h","lte":"now"}}}"#,
            "day",
            &date,
            Some(now)
        ),
        Some((9 * HOUR, now))
    );
    // Rounding: `now/h` rounds up in an inclusive upper bound.
    assert_eq!(
        bounds(
            r#"{"range":{"day":{"gte":"now-2h/h","lte":"now/h"}}}"#,
            "day",
            &date,
            Some(now + 5)
        ),
        Some((8 * HOUR, 11 * HOUR - 1))
    );
    assert_eq!(
        bounds(
            r#"{"range":{"day":{"gte":"1970-01-01T01:00:00Z"}}}"#,
            "day",
            &date,
            None
        ),
        Some((HOUR, i64::MAX))
    );
    // Without the search's instant, `now` is not read.
    assert_eq!(
        bounds(r#"{"range":{"day":{"gte":"now-1h"}}}"#, "day", &date, None),
        None
    );
}

// AC-3
#[test]
fn a_histogram_reserves_for_the_buckets_the_query_lets_match() {
    let shard = shard_of(Spec::new("query-bound", 200).segments_of(50));
    let body = |query: &str| {
        source(&format!(
            r#"{{"size":0,"query":{query},"aggs":{{"h":{{"histogram":{{"field":"n","interval":1}},
                "aggs":{{"c":{{"cardinality":{{"field":"n"}}}}}}}}}}}}"#
        ))
    };
    let all = body(r#"{"match_all":{}}"#);
    let narrow = body(r#"{"bool":{"filter":[{"range":{"n":{"gte":10,"lt":20}}}]}}"#);
    assert_eq!(
        keyed_subs::span_buckets(&shard, &all.aggs[0], ranges(&all)),
        Some(257)
    );
    // 10 to 19: nine intervals crossed, and the partial ones at both ends.
    assert_eq!(
        keyed_subs::span_buckets(&shard, &narrow.aggs[0], ranges(&narrow)),
        Some(11)
    );
    let wide = keyed_subs::reserved(&shard, &all.aggs, ranges(&all));
    let bounded = keyed_subs::reserved(&shard, &narrow.aggs, ranges(&narrow));
    assert_eq!(bounded * 200, wide * 11);
    // A range outside what the segments hold: no bucket.
    let none = body(r#"{"range":{"n":{"gte":1000}}}"#);
    assert_eq!(
        keyed_subs::span_buckets(&shard, &none.aggs[0], ranges(&none)),
        Some(0)
    );
    assert_eq!(keyed_subs::reserved(&shard, &none.aggs, ranges(&none)), 0);
}

// AC-4
#[test]
fn a_global_aggregation_ignores_the_query() {
    let shard = shard_of(Spec::new("query-global", 200).segments_of(50));
    let body = |query: &str, parent: &str| {
        source(&format!(
            r#"{{"size":0,"query":{query},"aggs":{{"g":{{{parent},"aggs":{{"h":{{"histogram":{{"field":"n","interval":1}},
                "aggs":{{"c":{{"cardinality":{{"field":"n"}}}}}}}}}}}}}}}}"#
        ))
    };
    let narrow = r#"{"range":{"n":{"gte":10,"lt":20}}}"#;
    let reserved = |s: &SearchSource| {
        fixed_subs::reserved(
            &shard,
            &s.aggs,
            QueryRanges::of(s.query.as_ref(), s.now_millis),
        )
    };
    let all = r#"{"match_all":{}}"#;
    let global = r#""global":{}"#;
    assert!(reserved(&body(all, global)) > 0);
    assert_eq!(
        reserved(&body(narrow, global)),
        reserved(&body(all, global))
    );
    // A `filter` sees only what the query matches.
    let filter = r#""filter":{"match_all":{}}"#;
    assert!(reserved(&body(narrow, filter)) < reserved(&body(all, filter)));
}

/// How many buckets with a document `body`'s histogram `h` makes: the engine's,
/// which hold the sketches.
fn made(shard: &crate::OpenShard<oss_blob::Emulator>, body: &SearchSource) -> usize {
    let parts = search(shard, "idx", body, &Analyzer::standard(None)).expect("searches");
    let mut out = Vec::new();
    write_aggregations(&mut out, &parts.aggregations).expect("writes");
    String::from_utf8(out)
        .expect("utf-8")
        .matches(r#""key":"#)
        .count()
}

// AC-3: the bound is never below the buckets a search under a query makes,
// and a multi-valued field is not bounded by the query.
#[test]
fn the_bound_under_a_query_is_at_least_the_buckets_made() {
    let shard = shard_of(
        Spec::new("query-made", 200)
            .segments_of(50)
            .with_multi_values(),
    );
    for (field, query) in [
        ("n", r#"{"range":{"n":{"gte":10,"lt":20}}}"#),
        (
            "n",
            r#"{"bool":{"must":[{"range":{"n":{"gt":30}}}],"filter":[{"range":{"n":{"lte":90}}}]}}"#,
        ),
        ("n", r#"{"range":{"n":{"gt":198}}}"#),
        ("n", r#"{"range":{"n":{"gte":500}}}"#),
        // Every document has a value from 0 to 9 and one from 1000 up: the
        // query matches all 200, whose 210 values the histogram buckets.
        ("mv", r#"{"range":{"mv":{"gte":0,"lte":9}}}"#),
    ] {
        let mut body = source(&format!(
            r#"{{"size":0,"query":{query},"aggs":{{"h":{{"histogram":{{"field":"{field}","interval":1,"min_doc_count":1}},
                "aggs":{{"c":{{"cardinality":{{"field":"n"}}}}}}}}}}}}"#
        ));
        body.set_now(150);
        let made = made(&shard, &body);
        let bound = keyed_subs::span_buckets(&shard, &body.aggs[0], ranges(&body));
        assert!(
            bound.is_none_or(|b| b >= made),
            "{query}: {bound:?} < {made}"
        );
        assert!(
            keyed_subs::buckets(&shard, &body.aggs[0], ranges(&body)) >= made,
            "{query}"
        );
        if field == "mv" {
            assert_eq!(made, 210);
        }
    }
}
