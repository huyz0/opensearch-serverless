//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use lucene_analysis::Analyzer;
use lucene_util::geo::GeoEncodingUtils;
use oss_format::{FieldBounds, GeoBound, GeoRange, PruningDigest};

use crate::dsl::parse_chunks;
use crate::mapping::Mapping;
use crate::prune_judge::excludes;

const MAPPING: &str = r#"{"properties":{"loc":{"type":"geo_point"},"other":{"type":"geo_point"},
    "area":{"type":"geo_shape"},"tag":{"type":"keyword"}}}"#;

fn lat(d: f64) -> i32 {
    GeoEncodingUtils::encode_latitude(d).expect("latitude")
}

fn lon(d: f64) -> i32 {
    GeoEncodingUtils::encode_longitude(d).expect("longitude")
}

/// A digest holding `loc` over the degrees given.
fn holding(lat_range: (f64, f64), lon_range: (f64, f64)) -> PruningDigest {
    PruningDigest::default().with_bounds(FieldBounds::default().with_geo(vec![GeoBound {
        name: "loc".to_owned(),
        range: GeoRange {
            lat: (lat(lat_range.0), lat(lat_range.1)),
            lon: (lon(lon_range.0), lon(lon_range.1)),
        },
    }]))
}

fn judged(query: &str, digest: &PruningDigest) -> bool {
    let mapping = Mapping::from_json(MAPPING).expect("mapping");
    let analyzer = Analyzer::standard(None);
    let body = format!(r#"{{"query":{query}}}"#);
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    excludes(source.query.as_ref(), &mapping, &analyzer, None, digest)
}

fn bbox(field: &str, top: f64, left: f64, bottom: f64, right: f64) -> String {
    format!(
        r#"{{"geo_bounding_box":{{"{field}":{{"top_left":{{"lat":{top},"lon":{left}}},"bottom_right":{{"lat":{bottom},"lon":{right}}}}}}}}}"#
    )
}

fn near(field: &str, distance: &str, lat: f64, lon: f64) -> String {
    format!(
        r#"{{"geo_distance":{{"distance":"{distance}","{field}":{{"lat":{lat},"lon":{lon}}}}}}}"#
    )
}

#[test]
fn a_bounding_box_judges_against_the_field_box() {
    let held = holding((10.0, 20.0), (30.0, 40.0));
    // Disjoint in latitude, in longitude.
    assert!(judged(&bbox("loc", 60.0, 30.0, 50.0, 40.0), &held));
    assert!(judged(&bbox("loc", 20.0, 50.0, 10.0, 60.0), &held));
    // Overlapping, inside, and touching the box.
    assert!(!judged(&bbox("loc", 25.0, 35.0, 15.0, 45.0), &held));
    assert!(!judged(&bbox("loc", 15.0, 32.0, 12.0, 38.0), &held));
    assert!(!judged(&bbox("loc", 30.0, 39.9, 19.9, 49.0), &held));
    // A field with no entry is a maybe.
    assert!(!judged(&bbox("other", 60.0, 30.0, 50.0, 40.0), &held));
}

#[test]
fn a_box_across_the_dateline_excludes_only_when_both_halves_miss() {
    let across = bbox("loc", 20.0, 170.0, 10.0, -170.0);
    assert!(judged(&across, &holding((10.0, 20.0), (30.0, 40.0))));
    assert!(!judged(&across, &holding((10.0, 20.0), (175.0, 176.0))));
    assert!(!judged(&across, &holding((10.0, 20.0), (-175.0, -174.0))));
}

#[test]
fn a_distance_judges_against_its_own_filter_box() {
    let held = holding((10.0, 20.0), (30.0, 40.0));
    assert!(judged(&near("loc", "10km", 50.0, 35.0), &held));
    assert!(judged(&near("loc", "10km", 15.0, 100.0), &held));
    assert!(!judged(&near("loc", "10km", 15.0, 35.0), &held));
    assert!(!judged(&near("loc", "4000km", 50.0, 35.0), &held));
    // Across the dateline and at a pole.
    let east = holding((0.0, 1.0), (179.9, 180.0));
    let west = holding((0.0, 1.0), (-180.0, -179.9));
    let away = holding((0.0, 1.0), (0.0, 1.0));
    for held in [&east, &west] {
        assert!(!judged(&near("loc", "50km", 0.5, 180.0), held));
    }
    assert!(judged(&near("loc", "50km", 0.5, 180.0), &away));
    let south = holding((-90.0, -80.0), (100.0, 101.0));
    assert!(!judged(&near("loc", "100km", -89.9, -30.0), &south));
    assert!(judged(&near("loc", "100km", 80.0, -30.0), &south));
}

#[test]
fn a_point_a_hair_inside_a_query_is_never_excluded() {
    // The held box is one point; the quantisation step is about 4e-8 degrees.
    let p = (45.123_456_789, 7.987_654_321);
    let held = holding((p.0, p.0), (p.1, p.1));
    let e = 1e-6;
    assert!(!judged(
        &bbox("loc", p.0 + e, p.1 - e, p.0 - e, p.1 + e),
        &held
    ));
    assert!(!judged(&bbox("loc", p.0, p.1 - e, p.0 - e, p.1 + e), &held));
    assert!(!judged(&near("loc", "1m", p.0, p.1), &held));
    // A box whose edge is a step beyond the point excludes, as the engine's does.
    assert!(judged(
        &bbox("loc", p.0 + 1.0, p.1 + 1e-4, p.0 - 1.0, p.1 + 1.0),
        &held
    ));
}

#[test]
fn only_what_must_match_is_followed() {
    let held = holding((10.0, 20.0), (30.0, 40.0));
    let out = bbox("loc", 60.0, 30.0, 50.0, 40.0);
    let inside = bbox("loc", 15.0, 32.0, 12.0, 38.0);
    for occur in ["should", "must_not"] {
        let q = format!(r#"{{"bool":{{"{occur}":[{out}],"must":[{inside}]}}}}"#);
        assert!(!judged(&q, &held), "{occur}");
    }
    let q = format!(r#"{{"bool":{{"filter":[{out}]}}}}"#);
    assert!(judged(&q, &held));
    let polygon = r#"{"geo_polygon":{"loc":{"points":[{"lat":60,"lon":30},{"lat":60,"lon":40},{"lat":50,"lon":35}]}}}"#;
    assert!(!judged(polygon, &held), "a polygon is a maybe");
}

#[test]
fn no_geo_bounds_judge_nothing() {
    let none = PruningDigest::default();
    assert!(!judged(&bbox("loc", 60.0, 30.0, 50.0, 40.0), &none));
    assert!(!judged(&near("loc", "10km", 50.0, 35.0), &none));
}

/// Great-circle metres, haversine on Lucene's mean earth radius.
fn metres(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (p1, p2) = (a.0.to_radians(), b.0.to_radians());
    let dl = (b.1 - a.1).to_radians();
    let h = ((p2 - p1) / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dl / 2.0).sin().powi(2);
    2.0 * 6_371_008.771_4 * h.sqrt().min(1.0).asin()
}

#[test]
fn a_distance_never_excludes_a_point_it_matches() {
    let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    for _ in 0..4000 {
        let centre = (next() * 180.0 - 90.0, next() * 360.0 - 180.0);
        let radius = 10f64.powf(next() * 6.5 + 0.5);
        let point = (
            (centre.0 + (next() - 0.5) * radius / 60_000.0).clamp(-90.0, 90.0),
            (centre.1 + (next() - 0.5) * radius / 60_000.0 + 540.0).rem_euclid(360.0) - 180.0,
        );
        let held = holding((point.0, point.0), (point.1, point.1));
        let query = near("loc", &format!("{radius}m"), centre.0, centre.1);
        if judged(&query, &held) {
            assert!(
                metres(centre, point) > radius - 1.0,
                "excluded a point {} m from the centre, radius {radius}: {centre:?} {point:?}",
                metres(centre, point)
            );
        }
    }
}
