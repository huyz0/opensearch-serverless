//! Grid aggregations parsed, reduced and written.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

// ARITH: test sizes are small constants; an overflow panics the test, which
// fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use crate::aggs::bucket::geo_cell::GridKind;
use crate::aggs::bucket::geo_cell_geohash as geohash;
use crate::aggs::bucket::geo_grid::{Bounds, GeoGridResult, GeoGridSpec, reduce, reduce_results};
use crate::aggs::bucket::geo_grid::{order_and_keep, write_geo_grid};
use crate::aggs::bucket::geo_grid_collect::{kind_of, node, spec_of, unmapped};
use crate::aggs::bucket::sub_values::BucketSubs;
use crate::aggs::metric::Metric;
use crate::aggs::partial::Value;
use crate::dsl::parse_chunks;

fn spec(body: &str) -> GeoGridSpec {
    let agg = parse_chunks([body.as_bytes()])
        .expect("parses")
        .aggs
        .remove(0);
    *agg.geo_grid.expect("a spec")
}

fn reason(body: &str) -> String {
    let failure = parse_chunks([body.as_bytes()])
        .expect_err("refused")
        .into_failure();
    let mut text = failure.reason.clone();
    if let Some(cause) = &failure.cause {
        text.push_str(" | ");
        text.push_str(&cause.reason);
    }
    text
}

fn grid(extra: &str) -> String {
    format!(r#"{{"aggs":{{"g":{{"geohash_grid":{{"field":"loc"{extra}}}}}}}}}"#)
}

#[test]
fn the_body_parses_with_its_defaults_and_options() {
    let s = spec(&grid(""));
    assert_eq!((s.precision, s.size, s.shard_size), (5, 10_000, 15_010));
    assert!(s.bounds.is_none() && s.missing.is_none());
    let s = spec(&grid(r#","precision":"3","size":2,"shard_size":1"#));
    // No shard keeps fewer than the size.
    assert_eq!((s.precision, s.size, s.shard_size), (3, 2, 2));
    assert_eq!(spec(&grid(r#","precision":2.5"#)).precision, 2);
    let s = spec(&grid(r#","size":3"#));
    assert_eq!(s.shard_size, 14);
    let s = spec(&grid(r#","missing":"1,2""#));
    assert_eq!(s.missing, Some((1.0, 2.0)));
    let s = spec(&grid(
        r#","bounds":{"top_left":{"lat":60,"lon":-130},"bottom_right":{"lat":30,"lon":-110}}"#,
    ));
    let b = s.bounds.expect("bounds");
    assert_eq!(
        (b.top, b.left, b.bottom, b.right),
        (60.0, -130.0, 30.0, -110.0)
    );
    // One corner is no bounds.
    assert!(
        spec(&grid(r#","bounds":{"top_left":{"lat":60,"lon":-130}}"#))
            .bounds
            .is_none()
    );
}

#[test]
fn bad_and_unserved_options_fail_as_java_fails() {
    for (extra, want) in [
        (
            r#","size":0"#,
            "[1:71] [geohash_grid] failed to parse field [size] | [size] must be greater than 0. Found [0] in [g]",
        ),
        (
            r#","shard_size":-1"#,
            "failed to parse field [shard_size] | [shardSize] must be greater than 0. Found [-1] in [g]",
        ),
        (
            r#","precision":"nope""#,
            "failed to parse field [precision] | For input string: \"nope\"",
        ),
        (
            r#","precision":100"#,
            "failed to parse field [precision] | Invalid geohash aggregation precision of 100. Must be between 1 and 12.",
        ),
        (r#","nope":1"#, "[geohash_grid] unknown field [nope]"),
        (
            r#","size":true"#,
            "[geohash_grid] size doesn't support values of type: VALUE_BOOLEAN",
        ),
        (r#","precision":"100km""#, "not supported by this node yet"),
        (r#","missing":"oops""#, "failed to parse field [missing]"),
    ] {
        let got = reason(&grid(extra));
        assert!(
            got.contains(want.trim_start_matches("[1:71] ")),
            "{extra}: {got}"
        );
    }
    assert_eq!(
        reason(r#"{"aggs":{"g":{"geohash_grid":{}}}}"#),
        "Required one of fields [field], but none were specified. "
    );
    // A precision past a kind's range is refused with that kind's message.
    let tile = reason(r#"{"aggs":{"g":{"geotile_grid":{"field":"loc","precision":30}}}}"#);
    assert!(tile.contains("29"), "{tile}");
}

#[test]
fn bounds_keep_the_points_inside_them_across_the_date_line() {
    let b = Bounds {
        top: 60.0,
        left: -130.0,
        bottom: 30.0,
        right: -110.0,
    };
    assert!(b.contains(45.0, -120.0));
    assert!(!b.contains(61.0, -120.0) && !b.contains(29.0, -120.0));
    assert!(!b.contains(45.0, -100.0) && !b.contains(45.0, -131.0));
    let across = Bounds {
        top: -10.0,
        left: 170.0,
        bottom: -25.0,
        right: -170.0,
    };
    assert!(across.contains(-20.0, 175.0) && across.contains(-20.0, -175.0));
    assert!(!across.contains(-20.0, 0.0));
}

#[test]
fn a_point_falls_in_the_cell_of_its_bounds_and_precision() {
    let at = |lat: f64, lon: f64| {
        let lat = lucene_util::geo::GeoEncodingUtils::encode_latitude(lat).expect("lat");
        let lon = lucene_util::geo::GeoEncodingUtils::encode_longitude(lon).expect("lon");
        (i64::from(lat) << 32) | (i64::from(lon) & 0xFFFF_FFFF)
    };
    let agg = parse_chunks([grid(r#","precision":3,"bounds":{"top_left":{"lat":60,"lon":-130},"bottom_right":{"lat":30,"lon":-110}}"#).as_bytes()])
        .expect("parses")
        .aggs
        .remove(0);
    let lucene_aggs::bucket_aggs::AggNode::SignificantTerms {
        cells: Some(cells),
        numeric: true,
        ..
    } = node(&agg)
    else {
        panic!("not a cell node")
    };
    let inside = cells.key(at(47.6062, -122.3321)).expect("kept");
    assert_eq!(geohash::key_text(inside), "c23");
    assert!(cells.key(at(40.7128, -74.006)).is_none());
}

#[test]
fn shards_reduce_to_the_most_documents_then_the_larger_cell() {
    let s = GeoGridSpec {
        size: 2,
        ..GeoGridSpec::new(GridKind::Geohash)
    };
    let part = |buckets: Vec<(i64, u64)>| {
        Value::GeoGrid(Box::new(GeoGridResult {
            spec: s.clone(),
            buckets,
            subs: BucketSubs::default(),
        }))
    };
    let parts = [
        part(vec![(5, 2), (6, 1), (9, 1)]),
        part(vec![(5, 1), (6, 2), (7, 3)]),
    ];
    let Some(Value::GeoGrid(r)) = reduce(&parts) else {
        panic!("a grid")
    };
    assert_eq!(r.buckets, vec![(7, 3), (6, 3)]);
    assert!(reduce(&[]).is_none());
    assert!(reduce(&[Value::ValueCount(1)]).is_none());
    // The one shard result as the response writes it.
    let mut out = Vec::new();
    let one = GeoGridResult {
        spec: s,
        buckets: vec![(geohash::encode(47.6062, -122.3321, 2), 4)],
        subs: BucketSubs::default(),
    };
    write_geo_grid(&mut out, &one).expect("writes");
    assert_eq!(
        String::from_utf8(out).expect("utf8"),
        r#""buckets":[{"key":"c2","doc_count":4}]"#
    );
    assert_eq!(reduce_results(&[&one]).buckets.len(), 1);
}

#[test]
fn buckets_are_ordered_with_their_sub_aggregation_lists() {
    let mut buckets = vec![(1, 1), (2, 3), (3, 3)];
    let mut subs = BucketSubs {
        meta: Vec::new(),
        empty: Vec::new(),
        lists: vec![
            vec![Value::ValueCount(10)],
            vec![Value::ValueCount(20)],
            vec![Value::ValueCount(30)],
        ],
    };
    order_and_keep(&mut buckets, &mut subs, 2);
    assert_eq!(buckets, vec![(3, 3), (2, 3)]);
    assert_eq!(
        subs.lists,
        vec![vec![Value::ValueCount(30)], vec![Value::ValueCount(20)]]
    );
}

#[test]
fn the_metric_names_its_grid_and_an_unmapped_field_has_no_cell() {
    assert_eq!(kind_of(Metric::GeohashGrid), Some(GridKind::Geohash));
    assert_eq!(kind_of(Metric::GeotileGrid), Some(GridKind::Tile));
    assert_eq!(kind_of(Metric::GeohexGrid), Some(GridKind::Hex));
    assert_eq!(kind_of(Metric::Min), None);
    let agg = parse_chunks([grid("").as_bytes()])
        .expect("parses")
        .aggs
        .remove(0);
    let Value::GeoGrid(r) = unmapped(&spec_of(&agg)) else {
        panic!("a grid")
    };
    assert!(r.buckets.is_empty());
    for kind in [GridKind::Geohash, GridKind::Tile, GridKind::Hex] {
        assert!(kind.name().ends_with("_grid"));
        assert!(kind.default_precision() > 0);
        let _ = kind.encode(1.0, 2.0, kind.default_precision());
        let _ = kind.key_text(0);
        let _ = kind.validate_precision(2);
    }
}
