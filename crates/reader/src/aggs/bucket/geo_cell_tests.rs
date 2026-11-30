//! The tile and hex cells against what OpenSearch 3.10.0 recorded
//! (`fixtures/geo-grid/aggs-geo-3.10.0.txt`, derived from
//! `fixtures/compat/geo/aggs-geo.json`): every document's points, quantised
//! as the index stores them, put through the cell function, equal each
//! recorded grid's keys and counts.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

// ARITH: test sizes are small constants; an overflow panics the test, which
// fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use std::collections::BTreeMap;

use lucene_util::geo::GeoEncodingUtils;

use super::{geo_cell_hex, geo_cell_tile};

const RECORDED: &str = include_str!("../../../../../fixtures/geo-grid/aggs-geo-3.10.0.txt");

struct Doc {
    id: String,
    kind: String,
    points: Vec<(f64, f64)>,
}

/// A point as the doc values hold it: encoded and decoded.
fn stored(lat: f64, lon: f64) -> (f64, f64) {
    let lat = GeoEncodingUtils::encode_latitude(lat).unwrap();
    let lon = GeoEncodingUtils::encode_longitude(lon).unwrap();
    (
        GeoEncodingUtils::decode_latitude(lat),
        GeoEncodingUtils::decode_longitude(lon),
    )
}

fn docs() -> Vec<Doc> {
    RECORDED
        .lines()
        .filter_map(|l| l.strip_prefix("doc|"))
        .map(|l| {
            let f: Vec<&str> = l.split('|').collect();
            let points = f[2]
                .split(';')
                .filter(|p| !p.is_empty())
                .map(|p| {
                    let (lat, lon) = p.split_once(',').unwrap();
                    stored(lat.parse().unwrap(), lon.parse().unwrap())
                })
                .collect();
            Doc {
                id: f[0].to_string(),
                kind: f[1].to_string(),
                points,
            }
        })
        .collect()
}

/// The recorded grids of one kind: precision, the documents it ran over and
/// the buckets in the order recorded.
type Grid = (u8, String, Vec<(String, u64)>);

fn grids(kind: &str) -> Vec<Grid> {
    RECORDED
        .lines()
        .filter_map(|l| l.strip_prefix("grid|"))
        .map(|l| l.splitn(4, '|').collect::<Vec<_>>())
        .filter(|f| f[0] == kind)
        .map(|f| {
            let (selector, buckets) = (f[2], f[3]);
            let buckets = buckets
                .split(',')
                .filter(|b| !b.is_empty())
                .map(|b| {
                    let (k, n) = b.rsplit_once(':').unwrap();
                    (k.to_string(), n.parse().unwrap())
                })
                .collect();
            (f[1].parse().unwrap(), selector.to_string(), buckets)
        })
        .collect()
}

fn selected(doc: &Doc, selector: &str) -> bool {
    match selector.split_once(':') {
        None => true,
        Some(("ids", ids)) => ids.split(',').any(|i| i == doc.id),
        Some(("kind", kind)) => doc.kind == kind,
        Some(_) => panic!("selector {selector}"),
    }
}

/// Each document counts once per distinct cell of its points.
fn counts(kind: &str, precision: u8, selector: &str) -> BTreeMap<String, u64> {
    let mut counts = BTreeMap::new();
    for doc in docs().iter().filter(|d| selected(d, selector)) {
        let mut cells: Vec<i64> = doc
            .points
            .iter()
            .map(|&(lat, lon)| match kind {
                "geotile" => geo_cell_tile::encode(lat, lon, precision),
                _ => geo_cell_hex::encode(lat, lon, precision),
            })
            .collect();
        cells.sort_unstable();
        cells.dedup();
        for cell in cells {
            let key = match kind {
                "geotile" => geo_cell_tile::key_text(cell),
                _ => geo_cell_hex::key_text(cell),
            };
            *counts.entry(key).or_insert(0) += 1;
        }
    }
    counts
}

fn check_recorded(kind: &str) {
    let recorded = grids(kind);
    assert!(recorded.len() >= 10, "{kind}: {} grids", recorded.len());
    for (precision, selector, buckets) in recorded {
        let want: BTreeMap<String, u64> = buckets.into_iter().collect();
        assert_eq!(
            counts(kind, precision, &selector),
            want,
            "{kind} precision {precision} over {selector}"
        );
    }
}

#[test]
fn the_tile_of_every_recorded_point_gives_the_recorded_grid() {
    check_recorded("geotile");
}

#[test]
fn the_hex_cell_of_every_recorded_point_gives_the_recorded_grid() {
    check_recorded("geohex");
}

#[test]
fn a_tile_packs_zoom_x_and_y_as_java_packs_them() {
    // Seattle at zoom 7 is 7/20/44.
    let hash = geo_cell_tile::encode(47.6062, -122.3321, 7);
    assert_eq!(hash, (7i64 << 58) | (20 << 29) | 44);
    assert_eq!(geo_cell_tile::key_text(hash), "7/20/44");
    // The largest zoom keeps 29 bits a coordinate.
    let top = geo_cell_tile::encode(-85.0, 179.999, 29);
    assert_eq!(geo_cell_tile::key_text(top), "29/536869420/535991563");
}

#[test]
fn the_poles_and_the_antimeridian_land_in_the_edge_tiles() {
    // North pole: the first row, South pole: the last, both column 4 of 8.
    assert_eq!(
        geo_cell_tile::key_text(geo_cell_tile::encode(90.0, 0.0, 3)),
        "3/4/0"
    );
    assert_eq!(
        geo_cell_tile::key_text(geo_cell_tile::encode(-90.0, 0.0, 3)),
        "3/4/7"
    );
    // -180 is the first column, +180 the last.
    assert_eq!(
        geo_cell_tile::key_text(geo_cell_tile::encode(0.0, -180.0, 3)),
        "3/0/4"
    );
    assert_eq!(
        geo_cell_tile::key_text(geo_cell_tile::encode(0.0, 180.0, 3)),
        "3/7/4"
    );
    // Zoom 0 is the one tile.
    assert_eq!(
        geo_cell_tile::key_text(geo_cell_tile::encode(12.0, 34.0, 0)),
        "0/0/0"
    );
}

#[test]
fn a_hex_key_is_the_index_in_lower_case_hex() {
    let cell = geo_cell_hex::encode(47.6062, -122.3321, 5);
    assert_eq!(geo_cell_hex::key_text(cell), "8528d543fffffff");
    assert_eq!(
        geo_cell_hex::key_text(geo_cell_hex::encode(47.6062, -122.3321, 0)),
        "8029fffffffffff"
    );
}

#[test]
fn a_point_with_no_cell_reads_as_zero() {
    assert_eq!(geo_cell_hex::encode(f64::NAN, 0.0, 5), 0);
    assert_eq!(geo_cell_hex::encode(0.0, f64::INFINITY, 5), 0);
}

#[test]
fn a_hex_precision_past_the_finest_reads_as_the_finest() {
    assert_eq!(
        geo_cell_hex::encode(10.0, 20.0, 99),
        geo_cell_hex::encode(10.0, 20.0, 15)
    );
}

#[test]
fn a_precision_out_of_range_is_refused_with_the_recorded_text() {
    assert_eq!(geo_cell_tile::validate_precision(29), Ok(29));
    assert_eq!(
        geo_cell_tile::validate_precision(100),
        Err("Invalid geotile_grid precision of 100. Must be between 0 and 29.".to_string())
    );
    assert_eq!(
        geo_cell_tile::validate_precision(-1),
        Err("Invalid geotile_grid precision of -1. Must be between 0 and 29.".to_string())
    );
    assert_eq!(geo_cell_hex::validate_precision(15), Ok(15));
    assert_eq!(
        geo_cell_hex::validate_precision(100),
        Err("Invalid precision of 100 . Must be between 0 and 15.".to_string())
    );
    assert_eq!(geo_cell_tile::DEFAULT_PRECISION, 7);
    assert_eq!(geo_cell_hex::DEFAULT_PRECISION, 5);
}

#[test]
fn a_hex_grid_is_found_among_the_aggregations_and_only_a_hex_grid() {
    use crate::dsl::parse_chunks;
    let tree = |aggs: &str| {
        let body = format!(r#"{{"aggs":{aggs}}}"#);
        parse_chunks([body.as_bytes()]).expect("parses").aggs
    };
    let grid = |kind: &str| format!(r#"{{"g":{{"{kind}":{{"field":"loc"}}}}}}"#);
    assert!(geo_cell_hex::in_tree(&tree(&grid("geohex_grid"))));
    assert!(!geo_cell_hex::in_tree(&tree(&grid("geotile_grid"))));
    assert!(!geo_cell_hex::in_tree(&tree(&grid("geohash_grid"))));
    assert!(!geo_cell_hex::in_tree(&[]));
    // A hex grid beside a metric is still found.
    assert!(geo_cell_hex::in_tree(&tree(
        r#"{"m":{"sum":{"field":"p"}},"g":{"geohex_grid":{"field":"loc"}}}"#
    )));
}
