//! docs/specs/field-geo-shape AC-6: `geo_shape` values as Lucene fields
//! (the mapping, AC-5, is in `geo_shape_mapping.rs`). The
//! triangles expected of a value are what `LatLonShape` gives for the
//! geometry the Java's indexer builds from it, written out here by hand.

// ARITH: test sizes are small; an overflow panics the test, which fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use lucene_codecs::field_infos::DocValuesType;
use lucene_index::document::{IndexableField, LatLonShape, ShapeTriangle};
use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_search::directory_reader::DirectoryReader;
use lucene_store::ByteBuffersDirectory;
use lucene_util::geo::{Line, Polygon};
use oss_doc::document::{self, FieldValue, ParsedDocument};
use oss_doc::lucene::{Indexer, Meta};
use oss_doc::mapping::{Mapping, MappingError, ParseOptions};

const VERSION: LuceneVersion = LuceneVersion {
    major: 10,
    minor: 4,
    bugfix: 0,
};

const ON: ParseOptions = ParseOptions {
    faiss_hnsw: false,
    knn: None,
    knn_models: false,
    nested: false,
    geo: true,
    percolator: false,
    wildcard: false,
    custom_analyzers: false,
};

fn mapping(params: &str) -> Result<Mapping, MappingError> {
    let json = format!(r#"{{"properties":{{"s":{{"type":"geo_shape"{params}}}}}}}"#);
    Mapping::parse_with(json.as_bytes(), ON)
}

/// The error and its causes, as (type, reason) pairs.
fn chain(e: &MappingError) -> Vec<(&'static str, String)> {
    let mut out = vec![(e.ty, e.reason.clone())];
    let mut at = e;
    while let Some(c) = &at.caused_by {
        out.push((c.ty, c.reason.clone()));
        at = c;
    }
    out
}

fn parse(params: &str, source: &str) -> Result<ParsedDocument, MappingError> {
    document::parse(&mapping(params).expect("maps"), "1", source.as_bytes())
}

/// The packed triangles and doc value of each value of `s`.
/// A value's packed triangles and doc value.
type Shape = (Vec<[u8; 28]>, Option<Vec<u8>>);

fn shapes(doc: &ParsedDocument) -> Vec<Shape> {
    doc.fields
        .iter()
        .filter(|(name, _)| name == "s")
        .map(|(_, v)| match v {
            FieldValue::GeoShape {
                triangles,
                doc_value,
            } => (triangles.clone(), doc_value.clone()),
            other => panic!("not a shape: {other:?}"),
        })
        .collect()
}

fn packed(triangles: &[ShapeTriangle]) -> Vec<[u8; 28]> {
    triangles.iter().map(|t| *t.packed()).collect()
}

fn doc_value(triangles: &[ShapeTriangle]) -> Vec<u8> {
    LatLonShape::create_doc_value_field_from_fields("s", triangles)
        .expect("doc value")
        .binary_value()
        .expect("bytes")
        .into_owned()
}

/// `LatLonShape.createIndexableFields` of a polygon given as (lon, lat) pairs.
fn polygon(ring: &[(f64, f64)]) -> Vec<ShapeTriangle> {
    let lons: Vec<f64> = ring.iter().map(|p| p.0).collect();
    let lats: Vec<f64> = ring.iter().map(|p| p.1).collect();
    let p = Polygon::new(&lats, &lons, Vec::new()).expect("polygon");
    LatLonShape::create_indexable_fields("s", &p).expect("triangles")
}

fn index(params: &str, source: &str) -> Result<ByteBuffersDirectory, String> {
    let m = mapping(params).expect("maps");
    let parsed = document::parse(&m, "1", source.as_bytes()).map_err(|e| e.to_string())?;
    let dir = ByteBuffersDirectory::new();
    {
        let mut w = IndexWriter::open(&dir, Vec::new(), "Lucene104", VERSION).expect("writer");
        w.enable_explicit_documents().expect("explicit");
        let mut indexer = Indexer::new();
        let meta = Meta {
            id: "1",
            seq_no: 0,
            primary_term: 1,
            version: 1,
            source: source.as_bytes(),
        };
        let doc = indexer
            .document(&mut w, &m, &parsed, &meta)
            .map_err(|e| e.to_string())?;
        w.add_explicit_documents(vec![doc]).expect("add");
        w.commit().expect("commit");
    }
    Ok(dir)
}

#[test]
fn a_polygon_indexes_lucene_s_triangles_and_their_doc_value() {
    // `prepare` gives the ring back starting at its second point (the
    // decomposer walks it from there), and Lucene tessellates that ring.
    let ring = [
        (10.0, 0.0),
        (10.0, 10.0),
        (0.0, 10.0),
        (0.0, 0.0),
        (10.0, 0.0),
    ];
    let want = polygon(&ring);
    let doc = parse("", r#"{"s":"POLYGON ((0 0, 10 0, 10 10, 0 10, 0 0))"}"#).expect("parses");
    assert_eq!(shapes(&doc), [(packed(&want), Some(doc_value(&want)))]);
    // GeoJSON reads to the same.
    let doc = parse(
        "",
        r#"{"s":{"type":"Polygon","coordinates":[[[0,0],[10,0],[10,10],[0,10],[0,0]]]}}"#,
    )
    .expect("parses");
    assert_eq!(shapes(&doc), [(packed(&want), Some(doc_value(&want)))]);
    // Without doc values, the triangles alone.
    let doc = parse(
        r#","doc_values":false"#,
        r#"{"s":"POLYGON ((0 0, 10 0, 10 10, 0 10, 0 0))"}"#,
    )
    .expect("parses");
    assert_eq!(shapes(&doc), [(packed(&want), None)]);
}

#[test]
fn points_and_lines_index_their_degenerate_triangles() {
    let doc = parse("", r#"{"s":"MULTIPOINT (1 2, 3 4)"}"#).expect("parses");
    let mut want = LatLonShape::create_point_fields("s", 2.0, 1.0).expect("point");
    want.extend(LatLonShape::create_point_fields("s", 4.0, 3.0).expect("point"));
    assert_eq!(shapes(&doc), [(packed(&want), Some(doc_value(&want)))]);
    let doc = parse("", r#"{"s":"LINESTRING (1 2, 3 4, 5 6)"}"#).expect("parses");
    let line = Line::new(&[2.0, 4.0, 6.0], &[1.0, 3.0, 5.0]).expect("line");
    let want = LatLonShape::create_line_fields("s", &line).expect("line");
    assert_eq!(shapes(&doc), [(packed(&want), Some(doc_value(&want)))]);
}

#[test]
fn a_polygon_across_the_dateline_indexes_both_pieces_with_the_mapping_s_orientation() {
    let value = r#"{"s":"POLYGON ((170 0, 190 0, 190 10, 170 10, 170 0))"}"#;
    // `prepare` cuts it into the eastern piece, then the western one.
    let mut want = polygon(&[
        (180.0, 0.0),
        (180.0, 10.0),
        (170.0, 10.0),
        (170.0, 0.0),
        (180.0, 0.0),
    ]);
    want.extend(polygon(&[
        (-180.0, 10.0),
        (-180.0, 0.0),
        (-170.0, 0.0),
        (-170.0, 10.0),
        (-180.0, 10.0),
    ]));
    let doc = parse("", value).expect("parses");
    assert_eq!(shapes(&doc), [(packed(&want), Some(doc_value(&want)))]);
    // A left-handed mapping reads the same ring as one wrapping the globe
    // the other way: `prepare` gives the western piece first, each ring
    // walked from another corner (the AC-4 fixture's row for it).
    let mut left = polygon(&[
        (-180.0, 0.0),
        (-180.0, 10.0),
        (-170.0, 10.0),
        (-170.0, 0.0),
        (-180.0, 0.0),
    ]);
    left.extend(polygon(&[
        (180.0, 10.0),
        (180.0, 0.0),
        (170.0, 0.0),
        (170.0, 10.0),
        (180.0, 10.0),
    ]));
    let doc = parse(r#","orientation":"left""#, value).expect("parses");
    assert_eq!(shapes(&doc), [(packed(&left), Some(doc_value(&left)))]);
}

#[test]
fn a_hole_and_each_member_of_a_multipolygon_are_indexed() {
    // The rings as `prepare` gives them back.
    let lons = [10.0, 10.0, 0.0, 0.0, 10.0];
    let lats = [0.0, 10.0, 10.0, 0.0, 0.0];
    let hole = Polygon::new(
        &[4.0, 4.0, 2.0, 2.0, 4.0],
        &[2.0, 4.0, 4.0, 2.0, 2.0],
        Vec::new(),
    )
    .expect("hole");
    let shell = Polygon::new(&lats, &lons, vec![hole]).expect("polygon");
    let want = LatLonShape::create_indexable_fields("s", &shell).expect("triangles");
    let doc = parse(
        "",
        r#"{"s":"POLYGON ((0 0, 10 0, 10 10, 0 10, 0 0), (2 2, 4 2, 4 4, 2 4, 2 2))"}"#,
    )
    .expect("parses");
    assert_eq!(shapes(&doc), [(packed(&want), Some(doc_value(&want)))]);
    let mut want = polygon(&[(1.0, 0.0), (1.0, 1.0), (0.0, 0.0), (1.0, 0.0)]);
    want.extend(polygon(&[(6.0, 5.0), (6.0, 6.0), (5.0, 5.0), (6.0, 5.0)]));
    let doc = parse(
        "",
        r#"{"s":"MULTIPOLYGON (((0 0, 1 0, 1 1, 0 0)), ((5 5, 6 5, 6 6, 5 5)))"}"#,
    )
    .expect("parses");
    assert_eq!(shapes(&doc), [(packed(&want), Some(doc_value(&want)))]);
}

#[test]
fn an_envelope_across_the_dateline_indexes_two_boxes() {
    let doc = parse("", r#"{"s":"BBOX (170, -170, 10, 0)"}"#).expect("parses");
    let mut want = polygon(&[
        (170.0, 0.0),
        (180.0, 0.0),
        (180.0, 10.0),
        (170.0, 10.0),
        (170.0, 0.0),
    ]);
    want.extend(polygon(&[
        (-180.0, 0.0),
        (-170.0, 0.0),
        (-170.0, 10.0),
        (-180.0, 10.0),
        (-180.0, 0.0),
    ]));
    assert_eq!(shapes(&doc), [(packed(&want), Some(doc_value(&want)))]);
    // A box that does not cross it is one.
    let doc = parse("", r#"{"s":"BBOX (0, 10, 10, 0)"}"#).expect("parses");
    let want = polygon(&[
        (0.0, 0.0),
        (10.0, 0.0),
        (10.0, 10.0),
        (0.0, 10.0),
        (0.0, 0.0),
    ]);
    assert_eq!(shapes(&doc), [(packed(&want), Some(doc_value(&want)))]);
}

#[test]
fn a_null_adds_nothing_and_an_array_adds_each_member() {
    assert!(shapes(&parse("", r#"{"s":null}"#).expect("parses")).is_empty());
    let doc = parse(
        r#","doc_values":false"#,
        r#"{"s":["POINT (1 2)",{"type":"Point","coordinates":[3,4]}]}"#,
    )
    .expect("parses");
    assert_eq!(shapes(&doc).len(), 2);
}

#[test]
fn a_second_value_with_doc_values_is_lucene_s_refusal() {
    let e = index("", r#"{"s":["POINT (1 2)","POINT (3 4)"]}"#).expect_err("refused");
    assert!(
        e.contains(
            "DocValuesField \"s\" appears more than once in this document (only one value is allowed per field)"
        ),
        "{e}"
    );
    index(
        r#","doc_values":false"#,
        r#"{"s":["POINT (1 2)","POINT (3 4)"]}"#,
    )
    .expect("indexes");
}

#[test]
fn the_field_is_seven_dimension_points_and_a_binary_doc_value() {
    let dir = index("", r#"{"s":"POLYGON ((0 0, 10 0, 10 10, 0 10, 0 0))"}"#).expect("indexes");
    let reader = DirectoryReader::open(&dir).expect("open");
    let segment = reader.segment_readers().first().expect("a segment");
    let info = segment.field_infos().field_by_name("s").expect("field");
    assert_eq!(
        (
            info.point_dimension_count,
            info.point_index_dimension_count,
            info.point_num_bytes
        ),
        (7, 4, 4)
    );
    assert_eq!(info.doc_values_type, DocValuesType::Binary);
    assert_eq!(segment.doc_freq("_field_names", b"s").expect("df"), 0);
    // Without doc values, `createFieldNamesField` lists it.
    let dir = index(r#","doc_values":false"#, r#"{"s":"POINT (1 2)"}"#).expect("indexes");
    let reader = DirectoryReader::open(&dir).expect("open");
    let segment = reader.segment_readers().first().expect("a segment");
    assert_eq!(segment.doc_freq("_field_names", b"s").expect("df"), 1);
}

#[test]
fn a_bad_value_fails_its_field_unless_ignore_malformed() {
    for bad in [
        r#""POLYGON ((0 0, 10 0, 10 10, 0 0)""#,
        r#""CIRCLE (0 0 10)""#,
        r#""GEOMETRYCOLLECTION EMPTY""#,
        r#""POLYGON ((0 0, 10 10, 10 0, 0 10, 0 0))""#,
        r#"{"type":"Point"}"#,
        "true",
    ] {
        let e = parse("", &format!(r#"{{"s":{bad}}}"#)).expect_err(bad);
        let c = chain(&e);
        assert_eq!(
            c[0],
            (
                "mapper_parsing_exception",
                "failed to parse field [s] of type [geo_shape]".to_owned()
            ),
            "{bad}"
        );
        assert!(c.len() > 1, "{bad}: no cause");
        let doc = parse(r#","ignore_malformed":true"#, &format!(r#"{{"s":{bad}}}"#)).expect(bad);
        assert!(shapes(&doc).is_empty(), "{bad}");
        assert_eq!(doc.ignored, ["s"], "{bad}");
    }
    // A circle names itself.
    let e = parse("", r#"{"s":"CIRCLE (0 0 10)"}"#).expect_err("circle");
    assert!(chain(&e).iter().any(|(_, r)| r.contains("circle")), "{e:?}");
    // An empty geometry has no triangles: without doc values it adds nothing to fail on.
    let doc = parse(
        r#","doc_values":false"#,
        r#"{"s":"GEOMETRYCOLLECTION EMPTY"}"#,
    )
    .expect("parses");
    assert_eq!(shapes(&doc), [(Vec::new(), None)]);
}

#[test]
fn ignore_z_value_and_coerce_reach_the_value_s_parser() {
    let e = parse(r#","ignore_z_value":false"#, r#"{"s":"POINT (1 2 3)"}"#).expect_err("z");
    assert!(e.to_string().contains("failed to parse field [s]"), "{e}");
    parse("", r#"{"s":"POINT (1 2 3)"}"#).expect("z ignored");
    let open = r#"{"s":{"type":"Polygon","coordinates":[[[0,0],[10,0],[10,10],[0,10]]]}}"#;
    parse("", open).expect_err("open ring");
    let doc = parse(r#","coerce":true"#, open).expect("closed");
    assert_eq!(shapes(&doc).len(), 1);
}

#[test]
fn copy_to_reaches_a_geo_shape_and_no_other_type() {
    let json = r#"{"properties":{"a":{"type":"geo_shape","copy_to":"b"},"b":{"type":"geo_shape","doc_values":false},"c":{"type":"geo_shape","copy_to":"k"},"k":{"type":"keyword"},"t":{"type":"keyword","copy_to":"b"}}}"#;
    let m = Mapping::parse_with(json.as_bytes(), ON).expect("maps");
    let doc =
        document::parse(&m, "1", br#"{"a":"POINT (1 2)","t":"POINT (3 4)"}"#).expect("parses");
    let names: Vec<&str> = doc
        .fields
        .iter()
        .filter(|(_, v)| matches!(v, FieldValue::GeoShape { .. }))
        .map(|(n, _)| n.as_str())
        .collect();
    assert_eq!(names, ["a", "b", "b"]);
    let e = document::parse(&m, "1", br#"{"c":"POINT (1 2)"}"#).expect_err("refused");
    assert!(e.is_unsupported(), "{e:?}");
}

#[test]
fn a_copy_into_a_geo_shape_does_not_copy_on() {
    // `parseCopyFields` does nothing inside a copy: `t` reaches `b`, not `c`.
    let json = r#"{"properties":{"t":{"type":"keyword","copy_to":"b"},"b":{"type":"geo_shape","doc_values":false,"copy_to":"c"},"c":{"type":"geo_shape"}}}"#;
    let m = Mapping::parse_with(json.as_bytes(), ON).expect("maps");
    let doc = document::parse(&m, "1", br#"{"t":"POINT (3 4)"}"#).expect("parses");
    let names: Vec<&str> = doc
        .fields
        .iter()
        .filter(|(_, v)| matches!(v, FieldValue::GeoShape { .. }))
        .map(|(n, _)| n.as_str())
        .collect();
    assert_eq!(names, ["b"]);
}

#[test]
fn a_collection_indexes_each_member_and_each_piece_of_a_cut_line() {
    let doc = parse(
        "",
        r#"{"s":"GEOMETRYCOLLECTION (GEOMETRYCOLLECTION (POINT (1 2), POINT (3 4)), LINESTRING (170 0, 190 0))"}"#,
    )
    .expect("parses");
    let mut want = LatLonShape::create_point_fields("s", 2.0, 1.0).expect("point");
    want.extend(LatLonShape::create_point_fields("s", 4.0, 3.0).expect("nested point"));
    for (lons, lats) in [([170.0, 180.0], [0.0, 0.0]), ([-180.0, -170.0], [0.0, 0.0])] {
        let line = Line::new(&lats, &lons).expect("line");
        want.extend(LatLonShape::create_line_fields("s", &line).expect("line"));
    }
    assert_eq!(shapes(&doc), [(packed(&want), Some(doc_value(&want)))]);
}
