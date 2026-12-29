//! docs/specs/field-geo-shape AC-8: the ids a `geo_shape` query returns over
//! documents written through the node, `geo_shape` points, boxes, a line and
//! a box across the dateline, and `geo_point` points, equal those worked out
//! here for each relation; the score is constant, its boost 0 unless named.
//! AC-9: `geo_bounding_box` and `geo_distance` reach the same shapes.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: test arithmetic is on small numbers; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use crate::suite_rig;

use suite_rig::{Cluster, wait_for};

const SHAPES: &str = r#"{"settings":{"index":{"number_of_shards":1}},"mappings":{"properties":{"s":{"type":"geo_shape"},"p":{"type":"geo_point"},"k":{"type":"keyword"}}}}"#;

/// Grid point `i` of 400: longitude `i % 20 - 10`, latitude `i / 20 - 10`.
fn grid(i: usize) -> (i64, i64) {
    ((i % 20) as i64 - 10, (i / 20) as i64 - 10)
}

/// Box `1000 + k`: half a degree wide around `(k, 0)`.
const BOXES: std::ops::Range<usize> = 0..10;
/// A line along latitude 5.5.
const LINE: usize = 2000;
/// A box from 170 east to 170 west.
const DATELINE: usize = 3000;
/// A box from longitude 3 to 4 and latitude 0 to 1, across the queries'
/// eastern edge at 3.5.
const STRADDLE: usize = 4000;

fn ids(text: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("\"_id\":\"") {
        rest = &rest[at + 7..];
        let end = rest.find('"').expect("closes");
        out.push(rest[..end].parse().expect("numeric id"));
    }
    out.sort_unstable();
    out
}

fn search(cluster: &Cluster, query: &str) -> Result<String, String> {
    let body = format!(r#"{{"size":1000,"_source":false,"query":{query}}}"#);
    let r = cluster.call(0, "POST", "/shapes/_search", Some(&body));
    if r.status == 200 {
        Ok(r.text())
    } else {
        Err(format!("{} {}", r.status, r.text()))
    }
}

fn cluster() -> Cluster {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    let made = cluster.call(0, "PUT", "/shapes", Some(SHAPES));
    assert_eq!(made.status, 200, "{}", made.text());
    let mut body = String::new();
    let mut doc = |id: usize, source: String| {
        body.push_str(&format!(
            "{{\"index\":{{\"_index\":\"shapes\",\"_id\":\"{id}\"}}}}\n{source}\n"
        ));
    };
    for i in 0..400 {
        let (lon, lat) = grid(i);
        doc(
            i,
            format!(
                r#"{{"s":{{"type":"point","coordinates":[{lon},{lat}]}},"p":{{"lat":{lat},"lon":{lon}}}}}"#
            ),
        );
    }
    for k in BOXES {
        doc(
            1000 + k,
            format!(
                r#"{{"s":{{"type":"envelope","coordinates":[[{},0.25],[{},-0.25]]}}}}"#,
                k as f64 - 0.25,
                k as f64 + 0.25
            ),
        );
    }
    doc(
        LINE,
        r#"{"s":"LINESTRING (-10.5 5.5, 9.5 5.5)"}"#.to_owned(),
    );
    doc(
        DATELINE,
        r#"{"s":{"type":"envelope","coordinates":[[170,10],[-170,-10]]}}"#.to_owned(),
    );
    doc(
        STRADDLE,
        r#"{"s":{"type":"envelope","coordinates":[[3,1],[4,0]]}}"#.to_owned(),
    );
    let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&body));
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    cluster
}

fn every_id() -> Vec<usize> {
    let mut all: Vec<usize> = (0..400).collect();
    all.extend(BOXES.map(|k| 1000 + k));
    all.extend([LINE, DATELINE, STRADDLE]);
    all
}

/// The ids, once the documents are searchable.
fn hits(cluster: &Cluster, query: &str) -> Vec<usize> {
    let mut got = None;
    wait_for("the query answers", 40, || match search(cluster, query) {
        Ok(text) => {
            got = Some(ids(&text));
            true
        }
        Err(e) => panic!("{e}"),
    });
    got.expect("answered")
}

fn shape(field: &str, shape: &str, relation: &str) -> String {
    format!(r#"{{"geo_shape":{{"{field}":{{"shape":{shape},"relation":"{relation}"}}}}}}"#)
}

// docs/specs/field-geo-shape AC-8
#[test]
fn each_relation_returns_the_ids_worked_out_here() {
    let cluster = cluster();
    // Longitudes -2.5 to 3.5, latitudes -1.5 to 4.5: grid points -2..=3 by
    // -1..=4, and boxes 0 to 3.
    let bbox = r#""BBOX (-2.5, 3.5, 4.5, -1.5)""#;
    let mut inside: Vec<usize> = (0..400)
        .filter(|&i| {
            let (lon, lat) = grid(i);
            (-2..=3).contains(&lon) && (-1..=4).contains(&lat)
        })
        .collect();
    assert_eq!(inside.len(), 36);
    inside.extend((0..4).map(|k| 1000 + k));
    inside.sort_unstable();
    // The straddling box meets the query but is not within it.
    let mut meets = inside.clone();
    meets.push(STRADDLE);
    assert_eq!(hits(&cluster, &shape("s", bbox, "intersects")), meets);
    assert_eq!(hits(&cluster, &shape("s", bbox, "within")), inside);
    let outside: Vec<usize> = every_id()
        .into_iter()
        .filter(|i| !meets.contains(i))
        .collect();
    assert_eq!(hits(&cluster, &shape("s", bbox, "disjoint")), outside);
    // Only box 2 holds a small square around (2, 0).
    let square = r#""POLYGON ((1.9 -0.1, 2.1 -0.1, 2.1 0.1, 1.9 0.1, 1.9 -0.1))""#;
    assert_eq!(hits(&cluster, &shape("s", square, "contains")), vec![1002]);
    // A box across the dateline meets only the dateline document.
    let east = r#"{"type":"envelope","coordinates":[[175,5],[-175,-5]]}"#;
    assert_eq!(
        hits(&cluster, &shape("s", east, "intersects")),
        vec![DATELINE]
    );
    // A thin band at latitude 5.5 meets only the line; so does a line across it.
    let band = r#""BBOX (-20, 20, 5.75, 5.25)""#;
    assert_eq!(hits(&cluster, &shape("s", band, "intersects")), vec![LINE]);
    let crossing = r#"{"type":"linestring","coordinates":[[0.5,5],[0.5,6]]}"#;
    assert_eq!(
        hits(&cluster, &shape("s", crossing, "intersects")),
        vec![LINE]
    );
    // A collection's members are each matched; a point is matched exactly.
    let both = r#""GEOMETRYCOLLECTION (POINT (4 4), POINT (-10 -10))""#;
    assert_eq!(
        hits(&cluster, &shape("s", both, "intersects")),
        vec![0, 294]
    );
}

// docs/specs/field-geo-shape AC-8
#[test]
fn a_point_field_answers_shapes_with_an_area() {
    let cluster = cluster();
    let bbox = r#""BBOX (-2.5, 3.5, 4.5, -1.5)""#;
    let want: Vec<usize> = (0..400)
        .filter(|&i| {
            let (lon, lat) = grid(i);
            (-2..=3).contains(&lon) && (-1..=4).contains(&lat)
        })
        .collect();
    assert_eq!(hits(&cluster, &shape("p", bbox, "intersects")), want);
    // A triangle whose sloping side, lat = 0.5 + 0.9 (lon - 0.5), passes
    // through no grid point.
    let triangle = r#""POLYGON ((0.5 0.5, 5.5 0.5, 5.5 5.0, 0.5 0.5))""#;
    let under: Vec<usize> = (0..400)
        .filter(|&i| {
            let (lon, lat) = grid(i);
            (1..=5).contains(&lon) && lat >= 1 && (lat as f64) < 0.5 + 0.9 * (lon as f64 - 0.5)
        })
        .collect();
    assert_eq!(hits(&cluster, &shape("p", triangle, "intersects")), under);
    // A circle of 120 km around (0, 0) holds the origin and its four
    // neighbours one degree (about 111 km) away, not the diagonals.
    let circle = r#"{"type":"circle","coordinates":[0,0],"radius":"120km"}"#;
    assert_eq!(
        hits(&cluster, &shape("p", circle, "intersects")),
        vec![190, 209, 210, 211, 230]
    );
    let within = search(&cluster, &shape("p", bbox, "within")).expect_err("refused");
    assert!(
        within.contains("WITHIN query relation not supported for Field [p]."),
        "{within}"
    );
    let point = search(
        &cluster,
        &shape("p", r#"{"type":"point","coordinates":[0,0]}"#, "intersects"),
    )
    .expect_err("refused");
    assert!(
        point.contains("Field [p] does not support point queries"),
        "{point}"
    );
}

// docs/specs/field-geo-shape AC-8
#[test]
fn the_score_is_the_boost_and_refusals_name_the_field() {
    let cluster = cluster();
    let at = r#"{"geo_shape":{"s":{"shape":"POINT (4 4)"}}}"#;
    let text = search(&cluster, at).expect("answers");
    assert!(text.contains("\"_score\":0.0"), "{text}");
    let boosted = r#"{"geo_shape":{"s":{"shape":"POINT (4 4)"},"boost":2}}"#;
    let text = search(&cluster, boosted).expect("answers");
    assert!(text.contains("\"_score\":2.0"), "{text}");
    let keyword = search(&cluster, r#"{"geo_shape":{"k":{"shape":"POINT (4 4)"}}}"#)
        .expect_err("a keyword field");
    assert!(
        keyword.contains("Field [k] is of unsupported type [keyword] for [geo_shape] query"),
        "{keyword}"
    );
    let missing = search(
        &cluster,
        r#"{"geo_shape":{"nope":{"shape":"POINT (4 4)"}}}"#,
    )
    .expect_err("unmapped");
    assert!(
        missing.contains("failed to find type for field [nope]"),
        "{missing}"
    );
    let ignored = search(
        &cluster,
        r#"{"geo_shape":{"nope":{"shape":"POINT (4 4)"},"ignore_unmapped":true}}"#,
    )
    .expect("ignored");
    assert!(ids(&ignored).is_empty(), "{ignored}");
}

// docs/specs/field-geo-shape AC-9
#[test]
fn bounding_box_and_distance_queries_reach_shape_fields() {
    let cluster = cluster();
    // The same box as `geo_shape`'s intersects: the grid points, boxes 0 to
    // 3, and the box across its eastern edge.
    let bbox = r#"{"geo_bounding_box":{"s":{"top_left":{"lat":4.5,"lon":-2.5},"bottom_right":{"lat":-1.5,"lon":3.5}}}}"#;
    let mut want: Vec<usize> = (0..400)
        .filter(|&i| {
            let (lon, lat) = grid(i);
            (-2..=3).contains(&lon) && (-1..=4).contains(&lat)
        })
        .collect();
    want.extend((0..4).map(|k| 1000 + k));
    want.push(STRADDLE);
    assert_eq!(hits(&cluster, bbox), want);
    // Across the dateline, as a WKT box.
    let east = r#"{"geo_bounding_box":{"s":{"wkt":"BBOX (175, -175, 5, -5)"}}}"#;
    assert_eq!(hits(&cluster, east), vec![DATELINE]);
    // Coerce wraps 185 east to 175 west first, as on a point field.
    let wrapped = r#"{"geo_bounding_box":{"validation_method":"coerce","s":{"top_left":{"lat":5,"lon":175},"bottom_right":{"lat":-5,"lon":185}}}}"#;
    assert_eq!(hits(&cluster, wrapped), vec![DATELINE]);
    // 120 km around (0, 0): the origin, its four neighbours, and box 0,
    // which holds the origin; box 1 is 0.75 degrees (83 km) away.
    let near = r#"{"geo_distance":{"distance":"120km","s":{"lat":0,"lon":0}}}"#;
    assert_eq!(
        hits(&cluster, near),
        vec![190, 209, 210, 211, 230, 1000, 1001]
    );
    // 40 km around 5.5 N 0.3 E meets only the line along latitude 5.5.
    let line = r#"{"geo_distance":{"distance":"40km","s":[0.3,5.5]}}"#;
    assert_eq!(hits(&cluster, line), vec![LINE]);
}
