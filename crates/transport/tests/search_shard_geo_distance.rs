//! The `geo_distance` aggregation of a forwarded shard search, against the
//! bytes `GeoDistanceAggregationBuilder.innerWriteTo` and
//! `InternalRange.doWriteTo` define at OpenSearch 3.10.0 (read from the Java
//! source; no recording of these bytes exists yet).

use oss_transport::actions::search_shard::*;
use oss_transport::stream::{Input, Output};

fn request(plane: bool, unit: u8) -> AggRequest {
    AggRequest {
        name: "g".to_owned(),
        kind: AggKind::GeoDistance,
        field: "loc".to_owned(),
        precision_threshold: None,
        percentiles: None,
        terms: None,
        histogram: None,
        ranges: Some(RangesRequest {
            ranges: vec![
                RangeAsk {
                    key: Some("near".to_owned()),
                    from: f64::NEG_INFINITY,
                    from_text: None,
                    to: 50.0,
                    to_text: None,
                },
                RangeAsk {
                    key: None,
                    from: 50.0,
                    from_text: None,
                    to: f64::INFINITY,
                    to_text: None,
                },
            ],
            keyed: true,
        }),
        geo: Some(GeoDistanceRequest {
            lat: 52.5,
            lon: 13.25,
            plane,
            unit,
        }),
        rare: None,
        multi: None,
        numeric_histogram: None,
        wrap_longitude: true,
        subs: Vec::new(),
    }
}

fn written(aggs: &[AggRequest]) -> Vec<u8> {
    let mut buf = Vec::new();
    aggs::write(aggs, &mut Output::new(&mut buf, 1 << 20)).expect("writes");
    buf
}

fn double(v: f64) -> [u8; 8] {
    v.to_bits().to_be_bytes()
}

#[test]
fn the_builder_ends_with_the_origin_ranges_keyed_distance_type_and_unit() {
    let wire = written(&[request(false, 3)]);
    let mut tail = Vec::new();
    tail.extend_from_slice(&double(52.5));
    tail.extend_from_slice(&double(13.25));
    tail.push(2); // two ranges
    tail.extend_from_slice(&[1, 4]); // a key, four bytes
    tail.extend_from_slice(b"near");
    tail.extend_from_slice(&double(f64::NEG_INFINITY));
    tail.extend_from_slice(&double(50.0));
    tail.push(0); // no key
    tail.extend_from_slice(&double(50.0));
    tail.extend_from_slice(&double(f64::INFINITY));
    tail.push(1); // keyed
    tail.push(1); // ARC, the second `GeoDistance`
    tail.push(3); // KILOMETERS, the fourth `DistanceUnit`
    // The builder is followed by the empty list of pipeline aggregations.
    tail.push(0);
    assert!(wire.ends_with(&tail), "{wire:?}");
}

#[test]
fn a_geo_distance_builder_reads_back() {
    for (plane, unit) in [(false, 3), (true, 8), (false, 0)] {
        let wire = written(&[request(plane, unit)]);
        let mut input = Input::new(&wire);
        let read = aggs::read(&mut input).expect("reads");
        input.finish("aggregations").expect("all read");
        assert_eq!(read, [request(plane, unit)]);
    }
}

#[test]
fn an_unknown_unit_or_distance_type_is_refused() {
    let wire = written(&[request(false, 3)]);
    let mut bad_unit = wire.clone();
    let at = bad_unit.len() - 2;
    bad_unit[at] = 9;
    assert!(aggs::read(&mut Input::new(&bad_unit)).is_err());
    let mut bad_type = wire;
    let at = bad_type.len() - 3;
    bad_type[at] = 2;
    assert!(aggs::read(&mut Input::new(&bad_type)).is_err());
}

#[test]
fn the_answer_is_named_geo_distance_and_laid_out_as_a_range() {
    let bucket = RangeBucketAnswer {
        key: "*-50.0".to_owned(),
        from: f64::NEG_INFINITY,
        to: 50.0,
        count: 3,
        subs: Vec::new(),
    };
    let answer = RangeAnswer {
        date_range: false,
        geo_distance: true,
        keyed: false,
        buckets: vec![bucket],
    };
    assert_eq!(answer.name(), "geo_distance");
    let mut buf = Vec::new();
    answer
        .write(false, &mut Output::new(&mut buf, 1 << 20))
        .expect("writes");
    let mut expected = vec![3];
    expected.extend_from_slice(b"raw");
    expected.extend_from_slice(&[0, 1, 6]);
    expected.extend_from_slice(b"*-50.0");
    expected.extend_from_slice(&double(f64::NEG_INFINITY));
    expected.extend_from_slice(&double(50.0));
    expected.extend_from_slice(&[3, 0]);
    assert_eq!(buf, expected);
}

#[test]
fn the_unit_and_distance_type_are_named_as_a_search_body_names_them() {
    let names = ["in", "yd", "ft", "km", "NM", "mm", "cm", "mi", "m"];
    for (unit, name) in (0u8..).zip(names) {
        let geo = request(false, unit).geo.expect("geo");
        assert_eq!(geo.unit_name(), name);
    }
    assert_eq!(request(true, 0).geo.expect("geo").distance_type(), "plane");
    assert_eq!(request(false, 0).geo.expect("geo").distance_type(), "arc");
}
