//! `geo_centroid` and `geo_bounds` under a grid aggregation
//! (docs/specs/geo-grid-geo-subs), as a Coordinate map sends them.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

// ARITH: offsets into a short answer and small state sizes; an overflow
// panics the test, which fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use lucene_analysis::Analyzer;
use oss_testkit::index::Spec;

use crate::OpenShard;
use crate::aggs::metric::collect::tests::shard_of;
use crate::aggs::metric::write_aggregations;
use crate::dsl::parse_chunks;
use crate::search::search;

fn written(shard: &OpenShard<oss_blob::Emulator>, aggs: &str) -> String {
    let body = format!(r#"{{"size":0,"aggs":{aggs}}}"#);
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    let parts = search(shard, "idx", &source, &Analyzer::standard(None)).expect("searches");
    let mut out = Vec::new();
    write_aggregations(&mut out, &parts.aggregations).expect("writes");
    String::from_utf8(out).expect("utf-8")
}

/// The text of `answer` from `"b":` to the end of the bucket it is in.
fn metrics_from<'a>(answer: &'a str, at: &str) -> &'a str {
    let from = answer.find(at).expect("the bucket") + at.len();
    let rest = &answer[from..];
    let start = rest.find(r#""b":"#).expect("metrics");
    let end = rest.find(r#""count":"#).expect("count");
    let tail = &rest[end..];
    &rest[start..end + tail.find('}').expect("end")]
}

// AC-1
#[test]
fn each_cell_answers_the_centroid_and_bounds_of_its_points() {
    // Point `i` is on the equator, `i` half degrees east: tiles of zoom 3
    // are 45 degrees wide, so they hold points 0 to 89, 90 to 179 and 180 to 199.
    let shard = shard_of(Spec::new("grid-subs", 200).segments_of(50).with_geo());
    let subs = r#""aggs":{"c":{"geo_centroid":{"field":"g"}},"b":{"geo_bounds":{"field":"g"}}}"#;
    let tiles = written(
        &shard,
        &format!(r#"{{"m":{{"geotile_grid":{{"field":"g","precision":3}},{subs}}}}}"#),
    );
    assert_eq!(
        metrics_from(&tiles, r#""key":"3/4/4","doc_count":90,"#),
        r#""b":{"bounds":{"top_left":{"lat":0.0,"lon":0.0},"bottom_right":{"lat":0.0,"lon":44.49999994598329}}},"c":{"location":{"lat":0.0,"lon":22.249999959021807},"count":90"#
    );
    // Each cell's metrics are those of its documents alone, at the top level.
    for (key, from, to) in [("3/4/4", 0, 89), ("3/5/4", 90, 179), ("3/6/4", 180, 199)] {
        let alone = written(
            &shard,
            &format!(
                r#"{{"m":{{"filter":{{"range":{{"n":{{"gte":{from},"lte":{to}}}}}}},{subs}}}}}"#
            ),
        );
        let count = to - from + 1;
        assert_eq!(
            metrics_from(&tiles, &format!(r#""key":"{key}","doc_count":{count},"#)),
            metrics_from(&alone, &format!(r#""doc_count":{count},"#)),
            "{key}"
        );
    }
    // The other grids hold the same sub-aggregations.
    for grid in [
        r#""geohash_grid":{"field":"g","precision":1}"#,
        r#""geohex_grid":{"field":"g","precision":0}"#,
    ] {
        let answer = written(&shard, &format!(r#"{{"m":{{{grid},{subs}}}}}"#));
        let cells = answer.matches(r#""key":"#).count();
        assert!(cells >= 2, "{grid}: {answer}");
        assert_eq!(answer.matches(r#""location":"#).count(), cells, "{answer}");
        assert_eq!(answer.matches(r#""top_left":"#).count(), cells, "{answer}");
    }
}

// AC-2
#[test]
fn each_cell_reserves_a_geo_state() {
    use crate::aggs::bucket::keyed_subs;
    use crate::aggs::bucket::query_ranges::QueryRanges;
    let shard = shard_of(Spec::new("grid-reserve", 200).segments_of(50).with_geo());
    let reserved = |sub: &str| {
        let body = format!(
            r#"{{"aggs":{{"m":{{"geotile_grid":{{"field":"g","precision":3}},"aggs":{{"s":{sub}}}}}}}}}"#
        );
        let aggs = parse_chunks([body.as_bytes()]).expect("parses").aggs;
        keyed_subs::reserved(&shard, &aggs, QueryRanges::NONE)
    };
    let scalar = reserved(r#"{"min":{"field":"n"}}"#);
    let extra = std::mem::size_of::<lucene_aggs::geo_aggs::GeoState>()
        - std::mem::size_of::<lucene_aggs::metric_aggs::MetricState>();
    // As many cells as the field has values: one a document.
    assert_eq!(
        reserved(r#"{"geo_centroid":{"field":"g"}}"#),
        scalar + 200 * extra
    );
    assert_eq!(
        reserved(r#"{"geo_bounds":{"field":"g"}}"#),
        scalar + 200 * extra
    );
}
