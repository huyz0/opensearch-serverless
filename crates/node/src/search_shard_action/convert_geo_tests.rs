//! A forwarded `geo_distance` as the search source the reader parses.

use oss_transport::actions::search_shard::{Bounds, Request};

use super::convert::search_source;

const FIXTURES: &str = include_str!("../../../../fixtures/search-shard/java-3.10.0.txt");

fn read(name: &str) -> oss_transport::actions::search_shard::Source {
    let hex = FIXTURES
        .lines()
        .find_map(|l| l.strip_prefix(name).and_then(|r| r.strip_prefix(' ')))
        .expect("a fixture");
    let bytes: Vec<u8> = hex
        .as_bytes()
        .chunks(2)
        .map(|p| u8::from_str_radix(std::str::from_utf8(p).expect("ascii"), 16).expect("hex"))
        .collect();
    Request::read(&bytes, &Bounds::DEFAULT)
        .expect("a request")
        .source
}

#[test]
fn a_geo_distance_becomes_the_body_the_reader_parses() {
    use oss_transport::actions::search_shard::{AggKind, AggRequest, RangeAsk, RangesRequest};
    let mut with = read("request.match_all");
    with.aggregations = vec![AggRequest {
        name: "g".to_owned(),
        kind: AggKind::GeoDistance,
        field: "loc".to_owned(),
        precision_threshold: None,
        percentiles: None,
        terms: None,
        histogram: None,
        ranges: Some(RangesRequest {
            ranges: vec![RangeAsk {
                key: Some("near".to_owned()),
                from: f64::NEG_INFINITY,
                from_text: None,
                to: 50.0,
                to_text: None,
            }],
            keyed: true,
        }),
        geo: Some(oss_transport::actions::search_shard::GeoDistanceRequest {
            lat: 52.5,
            lon: 13.25,
            plane: true,
            unit: 3,
        }),
        rare: None,
        multi: None,
        numeric_histogram: None,
        wrap_longitude: true,
        subs: Vec::new(),
    }];
    let s = search_source(&with).expect("a search source");
    let r = s.aggs[0].range.as_ref().expect("a range");
    let geo = r.geo.as_ref().expect("a geo spec");
    assert_eq!(geo.origin, (52.5, 13.25));
    assert_eq!(geo.unit_meters, 1000.0);
    assert!(geo.plane);
    assert!(r.keyed);
    assert_eq!(r.ranges[0].to, 50.0);
}
